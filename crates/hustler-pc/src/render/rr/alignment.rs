//! Where within their pixels this frame and the one before were drawn, and the camera of the one before, as the pass wants them.
//! All places are in pixels of the size that is drawn. Nothing here changes what NVIDIA's model itself is told.
//!
//! From Fidelity (`larp-gpu`'s `rr/alignment.rs`, GPL-3.0-or-later).
use super::Now;
use super::camera::Camera;

/// How the pass takes the place within a pixel the engine says (`LARP_RR_GUIDE_JITTER`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Jitter {
    #[default]
    Native,
    Off,
    Flip,
}

/// What has to be the same in two frames for the one to go on from the other.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct View {
    /// The upscaler's context, and the numbers of its depth and motion.
    pub(crate) context: usize,
    pub(crate) targets: [u32; 2],
    pub(crate) output: [u32; 2],
    pub(crate) at_output: bool,
    pub(crate) jittered: bool,
    pub(crate) inverted: bool,
    pub(crate) shift: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sample {
    pub(crate) view: View,
    pub(crate) native: [f32; 2],
}

impl Sample {
    pub(crate) fn usable(self) -> bool {
        self.native.into_iter().all(|j| j.is_finite() && j.abs() <= 1.0)
    }

    fn offset(self, mode: Jitter) -> [f32; 2] {
        match mode {
            Jitter::Native if self.usable() => self.native,
            Jitter::Flip if self.usable() => self.native.map(|j| -j),
            _ => [0.0; 2],
        }
    }
}

/// The last pass there was: when, which of the two histories it wrote, and of what.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Last {
    pub(crate) now: Now,
    pub(crate) wrote: usize,
    pub(crate) sample: Sample,
    pub(crate) camera: Option<Camera>,
    pub(crate) usable: bool,
}

impl Last {
    pub(crate) fn matches(&self, now: Sample) -> bool {
        self.usable && self.sample.view == now.view && self.sample.usable() && now.usable()
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Alignment {
    pub(crate) current: [f32; 2],
    pub(crate) previous: [f32; 2],
    pub(crate) delta: [f32; 2],
    /// The last frame's camera as rows from this frame's eye, wherever both frames have one.
    pub(crate) projection: Option<[[f32; 4]; 3]>,
    pub(crate) tan_half: [f32; 2],
}

pub(crate) fn align(now: Sample, camera: Option<&Camera>, previous: Option<&Last>, jitter: Jitter) -> Alignment {
    let mut a = Alignment { current: now.offset(jitter), ..Default::default() };
    let Some(last) = previous.filter(|last| last.matches(now)) else { return a };
    a.previous = last.sample.offset(jitter);
    if !now.view.jittered {
        a.delta = [0, 1].map(|i| a.previous[i] - a.current[i]);
    }
    if let (Some(cur), Some(old)) = (camera, &last.camera) {
        // The step between the two eyes, taken in double precision before it is made short.
        let eye = [0, 1, 2].map(|i| (cur.eye[i] - old.eye[i]) as f32);
        let rows = [old.right, old.up, old.back].map(|axis| [axis[0], axis[1], axis[2], axis[0] * eye[0] + axis[1] * eye[1] + axis[2] * eye[2]]);
        if rows.iter().flatten().all(|x| x.is_finite()) && old.tan_half.iter().all(|&x| x.is_finite() && x > 0.0) {
            (a.projection, a.tan_half) = (Some(rows), old.tan_half);
        }
    }
    a
}

/// Which history a pass reads, if any, and which it writes: it reads that of the frame just before this one, unless the engine starts anew.
pub(crate) fn history(last: Option<&Last>, now: Now, reset: bool) -> (Option<usize>, usize) {
    match last {
        None => (None, 0),
        Some(l) => {
            let follows = l.now.frame.wrapping_add(1) == now.frame && l.now.generation == now.generation && !reset;
            (follows.then_some(l.wrote), 1 - l.wrote)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(eye: [f64; 3]) -> Camera {
        Camera {
            eye,
            world_to_view: [[0.0; 4]; 4],
            view_to_clip: [[0.0; 4]; 4],
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            back: [0.0, 0.0, 1.0],
            tan_half: [1.0, 0.5],
            planes: [0.1, 1000.0],
        }
    }

    #[test]
    fn a_frame_goes_on_from_the_one_just_before_it() {
        let view = View { output: [3840, 2160], ..Default::default() };
        let (was, is) = (Sample { view, native: [0.25, -0.5] }, Sample { view, native: [-0.25, 0.125] });
        let last = Last { now: Now { frame: 9, generation: 2 }, wrote: 1, sample: was, camera: Some(camera([1e6, 0.0, 0.0])), usable: true };
        let now = Now { frame: 10, generation: 2 };
        assert_eq!(history(Some(&last), now, false), (Some(1), 0));
        assert_eq!(history(Some(&last), now, true), (None, 0));
        assert_eq!(history(Some(&last), Now { frame: 11, ..now }, false), (None, 0));
        assert_eq!(history(Some(&last), Now { generation: 3, ..now }, false), (None, 0));
        assert_eq!(history(None, now, false), (None, 0));
        // The step between the eyes is exact far from the middle of the world.
        let a = align(is, Some(&camera([1e6 + 0.125, 0.0, -2.0])), Some(&last), Jitter::Native);
        assert_eq!((a.current, a.previous, a.delta), (is.native, was.native, [0.5, -0.625]));
        assert_eq!(a.projection.unwrap().map(|r| r[3]), [0.125, 0.0, -2.0]);
        // Motion that has the places within pixels in it already gets none on top.
        let jittered = |s: Sample| Sample { view: View { jittered: true, ..s.view }, ..s };
        let a = align(jittered(is), None, Some(&Last { sample: jittered(was), ..last }), Jitter::Native);
        assert_eq!((a.delta, a.projection), ([0.0; 2], None));
        // Another size, another sample, or a place that is none: nothing goes on.
        let other = Sample { view: View { output: [1, 1], ..view }, ..is };
        assert_eq!(align(other, None, Some(&last), Jitter::Native).previous, [0.0; 2]);
        assert_eq!(align(Sample { native: [f32::NAN, 0.0], ..is }, None, Some(&last), Jitter::Native).current, [0.0; 2]);
        assert_eq!(align(is, None, Some(&last), Jitter::Flip).current, [0.25, -0.125]);
        assert_eq!(align(is, None, Some(&last), Jitter::Off).current, [0.0; 2]);
    }
}
