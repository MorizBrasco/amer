//! The camera the engine draws a frame with, as somebody wants it who makes something of the finished picture: how a place in the world comes before the
//! eye, and from there onto the picture.
//!
//! The engine keeps a record of each of its cameras. Which one a thread draws with it finds by a mark of the thread's; its own passes over the finished
//! picture take the near and far distance and the angle from there that they tell an upscaler. So a record whose numbers are those the upscaler was told
//! is the camera of that picture.
//!
//! Where all this is, and what NVIDIA wants of it, was found for larp (`apps/larp/src/hooks.rs`, `crates/larp-gpu/src/dlssfg.rs` on `prior-base`, after
//! larp-dilih; GPL-3.0-or-later).
use std::sync::atomic::{AtomicUsize, Ordering::*};

use larp_game::hooks::Hooks;

/// What the engine says of one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Camera {
    /// Its axes in the world: to the right, up, and back (it looks the other way); then where it is.
    pub(crate) axes: [[f32; 4]; 4],
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// From top to bottom, in degrees.
    pub(crate) angle: f32,
    /// Width by height.
    pub(crate) aspect: f32,
}

/// The same as matrices for rows, multiplied from the left: of the world before the eye, and from there into the picture, without the jitter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub(crate) from_world: [[f32; 4]; 4],
    pub(crate) to_clip: [[f32; 4]; 4],
    /// The near distance and the far one.
    pub(crate) planes: [f32; 2],
    /// Depth is one near and nought far away.
    pub(crate) near_is_one: bool,
}

type Row = [f64; 3];

fn dot(a: Row, b: Row) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Camera {
    /// `planes` in either order, and the angle from top to bottom in radians: what an upscaler was told of the picture. None: it is of another camera, or
    /// this is not one.
    pub(crate) fn view(&self, planes: [f32; 2], angle: f32, near_is_one: bool) -> Option<View> {
        let rows = self.axes.map(|row| [row[0], row[1], row[2]].map(f64::from));
        let [right, up, back, at] = rows;
        let sound = rows.iter().flatten().all(|v| v.is_finite());
        let unit = |a: Row| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: Row, b: Row| dot(a, b).abs() < 0.02;
        if !(sound && unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        let ordered = |a: f32, b: f32| [f64::from(a.min(b)), f64::from(a.max(b))];
        let ([near, far], told) = (ordered(self.near, self.far), ordered(planes[0], planes[1]));
        let (own, aspect) = (f64::from(self.angle).to_radians(), f64::from(self.aspect));
        if !(near > 0.0 && far > near && far.is_finite() && own > 0.01 && own < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        let same = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(same(near, told[0]) && same(far, told[1]) && same(own, angle.into())) {
            return None;
        }
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        let high = 1.0 / (own / 2.0).tan();
        let (a, b) = if near_is_one { (near / (far - near), near * far / (far - near)) } else { (far / (near - far), near * far / (near - far)) };
        let to_clip = [[high / aspect, 0.0, 0.0, 0.0], [0.0, high, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let single = |m: [[f64; 4]; 4]| m.map(|row| row.map(|v| v as f32));
        Some(View { from_world: single(from_world), to_clip: single(to_clip), planes: [near, far].map(|v| v as f32), near_is_one })
    }
}

/// Where the program is.
static BASE: AtomicUsize = AtomicUsize::new(0);

pub(super) fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    super::known(hooks.viewports.as_ref(), "the cameras' records")?;
    BASE.store(base, Release);
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// The one a test's thread draws with.
    pub(crate) static OF_A_TEST: std::cell::Cell<Option<Camera>> = const { std::cell::Cell::new(None) };
}

/// The one the calling thread draws with.
pub(crate) fn now() -> Option<Camera> {
    #[cfg(test)]
    if let Some(camera) = OF_A_TEST.get() {
        return Some(camera);
    }
    /// So many records there are.
    const RECORDS: i32 = 16;
    let (base, thread) = (BASE.load(Acquire), super::thread_block());
    let v = super::places().ok()?.viewports.as_ref()?;
    if base == 0 || thread == 0 {
        return None;
    }
    // SAFETY: the engine's word in the thread's own block, and its variables in the program that is mapped at `base`; the record is one of those there are.
    unsafe {
        let mark = ((thread + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(mark & v.thread_mask != 0)]) as *const i32).read_volatile();
        if !(0..RECORDS).contains(&index) {
            return None;
        }
        let record = base + v.table + index as usize * v.record;
        let axes = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, angle, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(Camera { axes, near, far, angle, aspect })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One that looks along x, a little above the ground, as the engine has them.
    pub(crate) fn camera() -> Camera {
        Camera { axes: [[0.0, -1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [-1.0, 0.0, 0.0, 0.0], [100.0, -50.0, 2.0, 1.0]], near: 0.15, far: 10000.0, angle: 50.0, aspect: 16.0 / 9.0 }
    }

    fn through(m: &[[f32; 4]; 4], p: [f64; 4]) -> [f64; 4] {
        std::array::from_fn(|j| (0..4).map(|i| p[i] * f64::from(m[i][j])).sum())
    }

    #[test]
    fn a_place_in_the_world_comes_onto_the_picture() {
        let v = camera().view([10000.0, 0.15], 50f32.to_radians(), true).expect("a camera");
        assert_eq!(v.planes, [0.15, 10000.0]);
        let shown = |p: [f64; 3]| {
            let eye = through(&v.from_world, [p[0], p[1], p[2], 1.0]);
            let c = through(&v.to_clip, eye);
            (eye, [c[0] / c[3], c[1] / c[3], c[2] / c[3]], c[3])
        };
        // Twenty metres ahead, in the middle: before the eye that is along minus z.
        let (eye, clip, away) = shown([120.0, -50.0, 2.0]);
        assert!((eye[2] + 20.0).abs() < 1e-3 && eye[0].abs() < 1e-3 && eye[1].abs() < 1e-3, "{eye:?}");
        assert!(clip[0].abs() < 1e-4 && clip[1].abs() < 1e-4 && (away - 20.0).abs() < 1e-3);
        // Depth is one at the near plane and nought at the far one, and says how far something is.
        let depth = |metres: f64| shown([100.0 + metres, -50.0, 2.0]).1[2];
        assert!((depth(0.15) - 1.0).abs() < 1e-3 && depth(10000.0).abs() < 1e-6);
        let (near, far) = (0.15, 10000.0);
        assert!((near * far / (near + depth(20.0) * (far - near)) - 20.0).abs() < 0.01);
        // The picture's upper and right edges.
        let up = 20.0 * 25f64.to_radians().tan();
        let (_, clip, _) = shown([120.0, -50.0 - up * 16.0 / 9.0, 2.0 + up]);
        assert!((clip[0] - 1.0).abs() < 1e-3 && (clip[1] - 1.0).abs() < 1e-3, "{clip:?}");
        // The other way round.
        let v = camera().view([0.15, 10000.0], 50f32.to_radians(), false).expect("a camera");
        let c = through(&v.to_clip, [0.0, 0.0, -10000.0, 1.0]);
        assert!((c[2] / c[3] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn another_camera_is_not_taken() {
        let (planes, angle) = ([10000.0, 0.15], 50f32.to_radians());
        let of = |c: Camera| c.view(planes, angle, true);
        assert!(of(camera()).is_some());
        assert!(camera().view([5000.0, 0.15], angle, true).is_none() && camera().view(planes, 1.2, true).is_none());
        assert!(camera().view([f32::NAN; 2], angle, true).is_none() && camera().view(planes, f32::NAN, true).is_none());
        // One that is none: axes that are not of length one or not square to each other, no numbers, no angle.
        let axes = |n: usize, row: [f32; 4]| {
            let mut c = camera();
            c.axes[n] = row;
            c
        };
        assert!(of(axes(0, [0.0, -2.0, 0.0, 0.0])).is_none() && of(axes(1, [-1.0, 0.0, 0.0, 0.0])).is_none() && of(axes(3, [f32::INFINITY, 0.0, 0.0, 1.0])).is_none());
        assert!(of(Camera { angle: 0.0, ..camera() }).is_none() && of(Camera { near: 0.0, ..camera() }).is_none() && of(Camera { aspect: f32::NAN, ..camera() }).is_none());
    }
}
