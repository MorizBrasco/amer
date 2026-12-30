//! How sharp the edges of the sun's shadows are (`sun_shadow_sharpness`).
//!
//! The engine makes an edge as wide as the sun is large in the sky, times how far what throws the shadow is from the ground: 0.53 degrees under a
//! clear sky, up to 10 under clouds. So a tall palm's fronds run together on the ground, beside a bush's sharp shadow. Two places of the shadows'
//! set-up turn those degrees into half an angle, with one factor from the program's constants. Here both read a number of ours, which is the engine's
//! as long as nobody asks for another. They read it with every frame, so a change shows at once. A smaller sun is no more work to draw.
//!
//! (Found and first made by Thanontos: CNF - Inevitable Build 1.0.17, GPL-3.0; on `prior-base` in `sunshadow.rs` and `sunreach.rs`.)
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

/// `vmulss xmm0, xmm0, [rip + ..]`, both: the width of the soft edges, and the same for the rest of the sun's shadows.
const READS: [usize; 2] = [0x0097_FEB0, 0x0097_EB10];
const LENGTH: usize = 8;
/// Where the engine has its factor: half a degree, as an angle.
const FACTOR: usize = 0x0615_BE20;
const ITS_OWN: u32 = 0x3C0E_FA35;

/// What the earlier layer has if nobody chooses: a sun of an eighth of the size.
const USUAL: f64 = 8.0;
/// (Never nothing: the engine divides by the width.)
const MOST: f64 = 20.0;

/// The factor asked for, as its bits, and where the engine reads it once that is ours (0: not yet).
static ASKED: AtomicU32 = AtomicU32::new(ITS_OWN);
static PLACE: AtomicUsize = AtomicUsize::new(0);

/// The factor for a sun so many times smaller; 1 is the engine's own.
fn factor(sharpness: f64) -> u32 {
    if sharpness > 1.0 { (f32::from_bits(ITS_OWN) / sharpness.min(MOST) as f32).to_bits() } else { ITS_OWN }
}

/// So many times sharper than the engine's own are the edges from the next frame on; none: as usual.
pub fn set(sharpness: Option<f64>) {
    ASKED.store(factor(sharpness.unwrap_or(USUAL)), Release);
    let place = PLACE.load(Acquire);
    if place != 0 {
        // SAFETY: a number of ours that stays, and that everybody reads and writes as one.
        unsafe { &*(place as *const AtomicU32) }.store(ASKED.load(Acquire), Release);
    }
}

/// The instruction at `at` that multiplies by the number at `number`; none: that is too far from it.
fn multiplies(at: usize, number: usize) -> Option<[u8; LENGTH]> {
    let far = i32::try_from(number as i64 - (at + LENGTH) as i64).ok()?;
    let [a, b, c, d] = far.to_le_bytes();
    Some([0xC5, 0xFA, 0x59, 0x05, a, b, c, d])
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    const WHAT: &str = "the sharpness of the sun's shadows";
    // SAFETY: a constant of the program's, by contract.
    if unsafe { ((base + FACTOR) as *const u32).read() } != ITS_OWN {
        return Err(format!("the engine: {WHAT}: the factor at +{FACTOR:#x} is another"));
    }
    let place = larp_loader::near_data(base + READS[0], 4).map_err(|e| format!("the engine: {WHAT}: {e}"))?;
    // SAFETY: ours, as large as a number, and nobody reads it yet.
    unsafe { &*(place as *const AtomicU32) }.store(ASKED.load(Acquire), Release);
    for at in READS {
        let [its, ours] = [(at, FACTOR), (base + at, place)].map(|(at, number)| multiplies(at, number));
        let (Some(its), Some(ours)) = (its, ours) else { return Err(format!("the engine: {WHAT}: our number is too far from +{at:#x}")) };
        // SAFETY: by contract: the same instruction with another number.
        unsafe { super::change(base, at, &its, &ours, WHAT) }?;
    }
    PLACE.store(place, Release);
    // (Somebody may have asked meanwhile.)
    // SAFETY: as above.
    unsafe { &*(place as *const AtomicU32) }.store(ASKED.load(Acquire), Release);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sharper_shadow_is_that_of_a_smaller_sun() {
        let angle = |sharpness| f32::from_bits(factor(sharpness));
        assert_eq!(angle(1.0), 0.5f32.to_radians());
        assert!((angle(2.0) - 0.25f32.to_radians()).abs() < 1e-8 && (angle(8.0) - 0.0625f32.to_radians()).abs() < 1e-8);
        assert!([0.0, -3.0, f64::NAN].iter().all(|&s| factor(s) == ITS_OWN));
        assert!(factor(500.0) == factor(MOST) && angle(500.0) > 0.0);
    }

    #[test]
    fn both_places_read_what_is_asked_for() {
        // (The instructions as the program has them.)
        assert_eq!(multiplies(READS[0], FACTOR), Some([0xC5, 0xFA, 0x59, 0x05, 0x68, 0xBF, 0x7D, 0x05]));
        assert_eq!(multiplies(READS[1], FACTOR), Some([0xC5, 0xFA, 0x59, 0x05, 0x08, 0xD3, 0x7D, 0x05]));
        assert_eq!(multiplies(0x1000, 0x2_0000_0000), None);
        // A stand-in for the program, whose constant lies far in.
        let mut image = vec![0u8; FACTOR + 4];
        let base = image.as_mut_ptr() as usize;
        // SAFETY: this test's own memory, which nobody runs.
        assert!(unsafe { install(base) }.is_err(), "another constant");
        image[FACTOR..].copy_from_slice(&ITS_OWN.to_le_bytes());
        // SAFETY: as above.
        assert!(unsafe { install(base) }.is_err(), "other instructions");
        for at in READS {
            image[at..][..LENGTH].copy_from_slice(&multiplies(at, FACTOR).unwrap());
        }
        // SAFETY: as above.
        unsafe { install(base) }.unwrap();
        let read = |at: usize| {
            let far = i32::from_le_bytes(image[at + 4..][..4].try_into().unwrap());
            // SAFETY: where the instruction would read: the number of ours, which stays.
            unsafe { ((base + at + LENGTH).wrapping_add_signed(far as isize) as *const u32).read() }
        };
        for (sharpness, bits) in [(None, factor(USUAL)), (Some(1.0), ITS_OWN), (Some(3.0), factor(3.0))] {
            set(sharpness);
            assert_eq!(READS.map(read), [bits; 2], "{sharpness:?}");
        }
        assert_eq!(image[FACTOR..], ITS_OWN.to_le_bytes(), "the constant itself stays");
    }
}
