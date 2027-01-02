// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) EngineHook / SavageCore contributors & Mandy (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! Double-precision view frustum corner unprojection (`LARP_VIEW_EDGES=0` opt-out).
//!
//! The engine unprojects screen corners to near/far world points by multiplying
//! three view matrices and inverting the product in `f32`. With near planes of
//! `0.05..0.15` and far planes at `10_000`, single-precision inversion loses
//! accuracy and shifts far frustum planes by hundreds of units each camera step,
//! causing objects near screen edges to cull out for a frame.
//!
//! Replaces `+0x55C_A220` with an exact `f64` adjugate unprojection using the
//! same three matrices (`+0x40`, `+0x80`, `+0x200`). Build 1.0.2.1 only.

use super::title_code::{self, Site};

const SWITCH: &str = "LARP_VIEW_EDGES";

/// View matrix offsets inside the title's view struct: world->camera, camera->clip, clip->pixels.
const MATRICES: [usize; 3] = [0x40, 0x80, 0x200];

/// Function entry at `+0x55C_A220` (`sub rsp, 0x88`).
const VIEW_CORNER: Site = Site { at: 0x55C_A220, bytes: &[0x48, 0x81, 0xEC, 0x88, 0x00, 0x00, 0x00] };
const SITES: [&Site; 1] = [&VIEW_CORNER];

type Matrix = [[f64; 4]; 4];

fn product(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|row| std::array::from_fn(|col| (0..4).map(|k| a[row][k] * b[k][col]).sum()))
}

/// Adjugate matrix (inverse up to scalar determinant, cancelled by homogeneous `w` division).
fn adjugate(m: &Matrix) -> Matrix {
    let minor = |a: usize, b: usize, c: usize, d: usize| m[a][c] * m[b][d] - m[b][c] * m[a][d];
    let upper = [
        minor(0, 1, 0, 1),
        minor(0, 1, 0, 2),
        minor(0, 1, 0, 3),
        minor(0, 1, 1, 2),
        minor(0, 1, 1, 3),
        minor(0, 1, 2, 3),
    ];
    let lower = [
        minor(2, 3, 0, 1),
        minor(2, 3, 0, 2),
        minor(2, 3, 0, 3),
        minor(2, 3, 1, 2),
        minor(2, 3, 1, 3),
        minor(2, 3, 2, 3),
    ];
    let first = |r: usize, s: &[f64; 6]| m[r][1] * s[5] - m[r][2] * s[4] + m[r][3] * s[3];
    let second = |r: usize, s: &[f64; 6]| m[r][0] * s[5] - m[r][2] * s[2] + m[r][3] * s[1];
    let third = |r: usize, s: &[f64; 6]| m[r][0] * s[4] - m[r][1] * s[2] + m[r][3] * s[0];
    let fourth = |r: usize, s: &[f64; 6]| m[r][0] * s[3] - m[r][1] * s[1] + m[r][2] * s[0];
    [
        [first(1, &lower), -first(0, &lower), first(3, &upper), -first(2, &upper)],
        [-second(1, &lower), second(0, &lower), -second(3, &upper), second(2, &upper)],
        [third(1, &lower), -third(0, &lower), third(3, &upper), -third(2, &upper)],
        [-fourth(1, &lower), fourth(0, &lower), -fourth(3, &upper), fourth(2, &upper)],
    ]
}

/// Unprojects `(x, y)` at depth `0.0` (near) and `1.0` (far) to world space.
fn points(matrices: [[[f32; 4]; 4]; 3], x: f32, y: f32) -> [[f32; 4]; 2] {
    let [camera, lens, screen] = matrices.map(|m| m.map(|row| row.map(f64::from)));
    let back = adjugate(&product(&product(&camera, &lens), &screen));
    [0.0, 1.0].map(|depth| {
        let at: [f64; 4] = std::array::from_fn(|k| {
            f64::from(x) * back[0][k] + f64::from(y) * back[1][k] + depth * back[2][k] + back[3][k]
        });
        [(at[0] / at[3]) as f32, (at[1] / at[3]) as f32, (at[2] / at[3]) as f32, 1.0]
    })
}

/// # Safety
/// Title calling convention: `view` points to a valid view struct and `near`/`far` are writable.
unsafe extern "system" fn corner(view: *const u8, x: f32, y: f32, near: *mut [f32; 4], far: *mut [f32; 4]) {
    // SAFETY: caller's contract; the three 4x4 f32 matrices sit at MATRICES offsets in `view`.
    unsafe {
        let [at_near, at_far] = points(MATRICES.map(|off| view.add(off).cast::<[[f32; 4]; 4]>().read()), x, y);
        near.write(at_near);
        far.write(at_far);
    }
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: verifies exact 7-byte prologue before writing the replacement jump.
    unsafe { title_code::compare(base, &SITES) }?;
    // SAFETY: verified function entry; title has not started.
    unsafe { larp_loader::replace(base + VIEW_CORNER.at, VIEW_CORNER.bytes, corner as *const () as usize) }
        .map_err(|e| format!("+{:#x}: {e}", VIEW_CORNER.at))
}

pub fn install(base: usize) {
    title_code::guard(
        SWITCH,
        "view edges precision fix (f64 frustum corners)",
        "keeps single-precision view corner unprojection",
        // SAFETY: called during engine::install before any title thread runs.
        || unsafe { place(base) },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::title_code::image::Image;

    const PIXELS: [f64; 2] = [1920.0, 1080.0];
    const FAR: f64 = 10_000.0;

    fn make_view(eye: [f64; 3], yaw: f64, pitch: f64, near: f64) -> [Matrix; 3] {
        let (sy, cy, sp, cp) = (yaw.sin(), yaw.cos(), pitch.sin(), pitch.cos());
        let axes = [[cy, sy, 0.0], [sy * sp, -cy * sp, cp], [sy * cp, -cy * cp, -sp]];
        let mut camera = [[0.0; 4]; 4];
        camera[3][3] = 1.0;
        for (k, axis) in axes.iter().enumerate() {
            for row in 0..3 {
                camera[row][k] = axis[row];
            }
            camera[3][k] = -(0..3).map(|row| axis[row] * eye[row]).sum::<f64>();
        }
        let depth = FAR / (near - FAR);
        let lens = [
            [1.25, 0.0, 0.0, 0.0],
            [0.0, 1.25 * 16.0 / 9.0, 0.0, 0.0],
            [0.0, 0.0, depth, -1.0],
            [0.0, 0.0, near * depth, 0.0],
        ];
        let [w, h] = PIXELS.map(|s| s / 2.0);
        [
            camera,
            lens,
            [[w, 0.0, 0.0, 0.0], [0.0, -h, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [w, h, 0.0, 1.0]],
        ]
    }

    fn project(view: &[Matrix; 3], p: [f32; 4]) -> [f64; 2] {
        let all = product(&product(&view[0], &view[1]), &view[2]);
        let at: [f64; 4] = std::array::from_fn(|k| (0..4).map(|r| f64::from(p[r]) * all[r][k]).sum());
        [at[0] / at[3], at[1] / at[3]]
    }

    fn to_f32(view: &[Matrix; 3]) -> [[[f32; 4]; 4]; 3] {
        view.map(|m| m.map(|r| r.map(|v| v as f32)))
    }

    #[test]
    fn far_corners_reproject_within_0_05_px_at_large_world_coords() {
        for near in [0.05, 0.15] {
            for step in 0..200 {
                let t = f64::from(step);
                let eye = [6000.0 * (t * 0.7).sin(), 6000.0 * (t * 1.3).cos(), 2.0 + t % 150.0];
                let v = make_view(eye, t * 0.37, 0.4 * (t * 0.9).sin(), near);
                for c in [[0.0, 0.0], [PIXELS[0], 0.0], PIXELS, [0.0, PIXELS[1]]] {
                    let [_, far] = points(to_f32(&v), c[0] as f32, c[1] as f32);
                    let at = project(&v, far);
                    let err = (at[0] - c[0]).hypot(at[1] - c[1]);
                    assert!(err < 0.05, "near={near} step={step}: err={err} px");
                }
            }
        }
    }

    #[test]
    fn corner_reads_matrices_and_singular_view_gives_non_finite() {
        #[repr(C, align(16))]
        struct View([f32; 0x240 / 4]);
        let mats = to_f32(&make_view([1500.0, -2500.0, 40.0], 2.1, 0.1, 0.05));
        let mut raw = View([f32::NAN; 0x240 / 4]);
        for (off, m) in MATRICES.into_iter().zip(&mats) {
            raw.0[off / 4..off / 4 + 16].copy_from_slice(m.as_flattened());
        }
        let (mut near, mut far) = ([0.0; 4], [0.0; 4]);
        // SAFETY: valid test struct and output buffers.
        unsafe { corner(raw.0.as_ptr().cast(), 1920.0, 0.0, &mut near, &mut far) };
        assert_eq!([near, far], points(mats, 1920.0, 0.0));
        assert!(near.iter().chain(&far).all(|v| v.is_finite()));

        let [sn, sf] = points([[[0.0; 4]; 4]; 3], 0.0, 0.0);
        assert!(sn[..3].iter().chain(&sf[..3]).all(|v| !v.is_finite()));
    }

    #[test]
    fn refuses_any_single_byte_mismatch_without_writing() {
        let image = Image::new(&SITES);
        image.refuses_other_code(&SITES, place);
    }
}
