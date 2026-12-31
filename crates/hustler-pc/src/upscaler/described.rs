// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What the engine says to an upscaler, in the words of AMD's public interface for one (FidelityFX: `ffx_api.h`, `ffx_upscale.h`): what each call's
//! description has where, and the two questions that have an answer without an upscaler.
//!
//! Which fields this build of the engine fills in, and with what, was found for larp (`crates/larp-gpu/src/dlss.rs` on `prior-base`; GPL-3.0-or-later).

/// What a call answers.
pub(super) const DONE: u32 = 0;
pub(super) const FAILED: u32 = 1;
pub(super) const NOT_KNOWN: u32 = 2;
pub(super) const NO_SENSE: u32 = 6;

/// What a description is of: its first word.
pub(super) const UPSCALER: u64 = 0x1_0000;
pub(super) const PICTURE: u64 = 0x1_0001;
const PLACES: u64 = 0x1_0004;
const PLACE: u64 = 0x1_0005;
const MEMORY: u64 = 0x1_0008;

/// How the engine's pictures are, said once for an upscaler.
pub(super) const BRIGHT: u32 = 1;
pub(super) const MOTION_OF_OUTPUT: u32 = 1 << 1;
pub(super) const MOTION_WITH_JITTER: u32 = 1 << 2;
pub(super) const NEAR_IS_ONE: u32 = 1 << 3;
pub(super) const FINDS_EXPOSURE: u32 = 1 << 5;

/// A description of the engine's.
#[derive(Clone, Copy)]
pub(super) struct Description(*const u8);

impl Description {
    /// # Safety
    /// `at` is a whole description as the engine fills it in, or nothing; it is there as long as this is used.
    pub(super) unsafe fn at(at: *const u8) -> Option<Description> {
        (!at.is_null()).then_some(Description(at))
    }

    fn get<T: Copy>(self, at: usize) -> T {
        // SAFETY: the contract of [`Self::at`], and the places are those of the interface.
        unsafe { self.0.add(at).cast::<T>().read_unaligned() }
    }

    pub(super) fn of(self) -> u64 {
        self.get(0)
    }
}

/// An upscaler is to be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    pub(super) how: u32,
    /// The largest picture it gets, and the largest it makes.
    pub(super) drawn: [u32; 2],
    pub(super) output: [u32; 2],
}

impl Wanted {
    pub(super) fn of(d: Description) -> Wanted {
        Wanted { how: d.get(0x10), drawn: d.get(0x14), output: d.get(0x1C) }
    }
}

/// A picture is to be made large.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Picture {
    /// The engine's list it is to be done in.
    pub(super) list: usize,
    /// The API's objects of the engine's pictures; nought: there is none.
    pub(super) colour: usize,
    pub(super) depth: usize,
    pub(super) motion: usize,
    pub(super) exposure: usize,
    pub(super) reactive: usize,
    pub(super) transparency: usize,
    pub(super) output: usize,
    /// Where in its pixels the picture was drawn, in pixels off their middle.
    pub(super) jitter: [f32; 2],
    /// What makes pixels of the motion's numbers.
    pub(super) motion_scale: [f32; 2],
    pub(super) drawn: [u32; 2],
    pub(super) upscaled: [u32; 2],
    pub(super) milliseconds: f32,
    /// What the engine has multiplied the colours with.
    pub(super) exposed: f32,
    /// What was before has nothing to do with it.
    pub(super) anew: bool,
    /// How far away the camera's near and far plane are (in this order or the other), and its angle from top to bottom, in radians.
    pub(super) planes: [f32; 2],
    pub(super) angle: f32,
    /// Wishes for AMD's own (what to show for a test, and so on).
    pub(super) wishes: u32,
}

impl Picture {
    pub(super) fn of(d: Description) -> Picture {
        Picture {
            list: d.get(0x10),
            // (Each with what else the interface says of it: 0x30 bytes.)
            colour: d.get(0x18),
            depth: d.get(0x48),
            motion: d.get(0x78),
            exposure: d.get(0xA8),
            reactive: d.get(0xD8),
            transparency: d.get(0x108),
            output: d.get(0x138),
            jitter: d.get(0x168),
            motion_scale: d.get(0x170),
            drawn: d.get(0x178),
            upscaled: d.get(0x180),
            milliseconds: d.get(0x190),
            exposed: d.get(0x194),
            anew: d.get::<u8>(0x198) != 0,
            planes: d.get(0x19C),
            angle: d.get(0x1A4),
            wishes: d.get(0x1AC),
        }
    }

    /// The same without numbers that are none: an upscaler takes them into its memory of the picture, and there they spread.
    /// (Found by ZerefDragnee1l.)
    pub(super) fn sound(self) -> Picture {
        let or = |v: f32, fine: bool, usual: f32| if v.is_finite() && fine { v } else { usual };
        Picture {
            jitter: self.jitter.map(|v| or(v, true, 0.0)),
            motion_scale: self.motion_scale.map(|v| or(v, v != 0.0, 1.0)),
            milliseconds: or(self.milliseconds, self.milliseconds >= 0.0, 16.667),
            exposed: or(self.exposed, self.exposed > 0.0, 1.0),
            ..self
        }
    }
}

/// How many places within a pixel there are before they begin again: more of them the smaller the drawn picture is.
fn places(drawn: u32, output: u32) -> i32 {
    (8.0 * (output as f32 / drawn as f32).powi(2)) as i32
}

/// The digits of `n` in base `base` behind the point, the last one first (Halton's row).
fn mirrored(mut n: u32, base: u32) -> f32 {
    let (mut digit, mut all) = (1.0f32, 0.0f32);
    while n > 0 {
        digit /= base as f32;
        all += digit * (n % base) as f32;
        n /= base;
    }
    all
}

/// The place for a frame, off the pixel's middle.
fn place(frame: i32, of: i32) -> [f32; 2] {
    let n = frame.rem_euclid(of) as u32 + 1;
    [mirrored(n, 2) - 0.5, mirrored(n, 3) - 0.5]
}

/// Answers a question into the places the description names.
///
/// # Safety
/// The places are the asker's, or nothing.
pub(super) unsafe fn answer(d: Description) -> u32 {
    match d.of() {
        PLACES => {
            let (drawn, output, to): (u32, u32, *mut i32) = (d.get(0x10), d.get(0x14), d.get(0x18));
            if drawn == 0 || to.is_null() {
                return NO_SENSE;
            }
            // SAFETY: by contract.
            unsafe { to.write_unaligned(crate::render::rr::places(places(drawn, output))) };
        }
        PLACE => {
            let (frame, of, to): (i32, i32, [*mut f32; 2]) = (d.get(0x10), d.get(0x14), d.get(0x18));
            if of <= 0 || to.iter().any(|to| to.is_null()) {
                return NO_SENSE;
            }
            // SAFETY: by contract.
            to.iter().zip(place(frame, of)).for_each(|(to, v)| unsafe { to.write_unaligned(v) });
        }
        // (How much of the card's memory it takes, and how much of that could be shared: the engine only shows it.)
        MEMORY => {
            let to: *mut [u64; 2] = d.get(0x10);
            if to.is_null() {
                return NO_SENSE;
            }
            // SAFETY: by contract.
            unsafe { to.write_unaligned([0; 2]) };
        }
        _ => return NOT_KNOWN,
    }
    DONE
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A description a test fills in.
    pub(in super::super) struct Written([u64; 64]);

    impl Written {
        pub(in super::super) fn new(of: u64) -> Written {
            let mut all = [0; 64];
            all[0] = of;
            Written(all)
        }
        pub(in super::super) fn with<T>(mut self, at: usize, value: T) -> Written {
            assert!(at + size_of::<T>() <= size_of_val(&self.0));
            // SAFETY: within the words.
            unsafe { self.0.as_mut_ptr().cast::<u8>().add(at).cast::<T>().write_unaligned(value) };
            self
        }
        pub(in super::super) fn at(&self) -> *const u8 {
            self.0.as_ptr().cast()
        }
    }

    fn of(w: &Written) -> Description {
        // SAFETY: there for the test, and larger than any.
        unsafe { Description::at(w.at()) }.unwrap()
    }

    #[test]
    fn a_description_is_read_where_the_interface_has_it() {
        let w = Written::new(UPSCALER).with(0x10, BRIGHT | NEAR_IS_ONE).with(0x14, [1920u32, 1088]).with(0x1C, [3840u32, 2160]);
        assert_eq!((of(&w).of(), Wanted::of(of(&w))), (UPSCALER, Wanted { how: 9, drawn: [1920, 1088], output: [3840, 2160] }));

        // (The header is 16 bytes, an object with what is said of it 0x30, in the order of the interface.)
        let object = |n: usize| 0x18 + 0x30 * n;
        let w = [0x100usize, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700].into_iter().enumerate().fold(Written::new(PICTURE).with(0x10, 0x50usize), |w, (n, v)| w.with(object(n), v));
        let w = w.with(object(7), [0.25f32, -0.5, -1920.0, -1088.0]).with(0x178, [1920u32, 1088, 3840, 2160]);
        let w = w.with(0x190, [8.3f32, 1.5]).with(0x198, 1u8).with(0x19C, [10000.0f32, 0.15, 0.8]).with(0x1AC, 2u32);
        let p = Picture::of(of(&w));
        let want = Picture {
            list: 0x50,
            colour: 0x100,
            depth: 0x200,
            motion: 0x300,
            exposure: 0x400,
            reactive: 0x500,
            transparency: 0x600,
            output: 0x700,
            jitter: [0.25, -0.5],
            motion_scale: [-1920.0, -1088.0],
            drawn: [1920, 1088],
            upscaled: [3840, 2160],
            milliseconds: 8.3,
            exposed: 1.5,
            anew: true,
            planes: [10000.0, 0.15],
            angle: 0.8,
            wishes: 2,
        };
        assert_eq!(p, want);
        // What makes sense stays as it is.
        assert_eq!(p.sound(), want);
        let bad = Picture { jitter: [f32::NAN, 0.5], motion_scale: [0.0, f32::INFINITY], milliseconds: -1.0, exposed: 0.0, ..want };
        assert_eq!(bad.sound(), Picture { jitter: [0.0, 0.5], motion_scale: [1.0, 1.0], milliseconds: 16.667, exposed: 1.0, ..want });
        // SAFETY: nothing.
        assert!(unsafe { Description::at(std::ptr::null()) }.is_none());
    }

    #[test]
    fn a_frame_has_its_place_within_the_pixel() {
        // As AMD's library has them: eight for a picture drawn as large as it is shown, thirty-two for one of half its width.
        assert_eq!([(3840, 3840), (2560, 3840), (1920, 3840), (1280, 3840)].map(|(d, o)| places(d, o)), [8, 18, 32, 72]);
        assert_eq!([0, 1, 2, 8].map(|n| place(n, 8)[0]), [0.0, -0.25, 0.25, 0.0]);
        let third = place(0, 8)[1];
        assert!((third + 1.0 / 6.0).abs() < 1e-6, "{third}");
        assert_eq!(place(-1, 8), place(7, 8));
        // All of them together are in the middle.
        let sum = (0..8).map(|n| place(n, 8)).fold([0.0f32; 2], |a, b| [a[0] + b[0], a[1] + b[1]]);
        assert!(sum[0].abs() < 1.0 && sum[1].abs() < 1.0, "{sum:?}");
    }

    #[test]
    fn a_question_gets_its_answer_where_it_wants_it() {
        let (mut count, mut x, mut y, mut memory) = (0i32, 9.0f32, 9.0f32, [7u64; 2]);
        // SAFETY: places of this test's.
        unsafe {
            assert_eq!(answer(of(&Written::new(PLACES).with(0x10, [1920u32, 3840]).with(0x18, &raw mut count))), DONE);
            assert_eq!(answer(of(&Written::new(PLACE).with(0x10, [1i32, 32]).with(0x18, [&raw mut x, &raw mut y]))), DONE);
            assert_eq!(answer(of(&Written::new(MEMORY).with(0x10, &raw mut memory))), DONE);
            assert_eq!((count, [x, y], memory), (32, place(1, 32), [0; 2]));
            // Nowhere to put it, or no picture at all.
            assert_eq!(answer(of(&Written::new(PLACES).with(0x10, [1920u32, 3840]))), NO_SENSE);
            assert_eq!(answer(of(&Written::new(PLACES).with(0x14, 3840u32).with(0x18, &raw mut count))), NO_SENSE);
            assert_eq!(answer(of(&Written::new(PLACE).with(0x18, [&raw mut x, &raw mut y]))), NO_SENSE);
            assert_eq!(answer(of(&Written::new(0x1_0002))), NOT_KNOWN);
        }
    }
}
