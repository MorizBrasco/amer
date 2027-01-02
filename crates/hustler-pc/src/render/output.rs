// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! How large the window's buffers are, and where in them the engine's picture lies (`docs/PC_RENDER.md`, "Present").
//!
//! The engine makes pictures of a few sizes, all of one shape. With buffers in the picture's size it is Windows that makes them as large as the
//! window, and it does so for the width and the height by themselves: on a screen of another shape everything is drawn out. Buffers larger than the
//! screen are shown by the desktop, never by themselves, so a screen of variable refresh does not follow them.
//!
//! With buffers in the size of the window's inside the present makes the picture larger or smaller itself, keeps its shape, and shows the interface,
//! which has a size of its own, as sharp as the window can.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// What the window's buffers are as large as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    /// The engine's picture.
    Picture,
    /// The inside of the window; that is the screen, if the window covers it.
    Screen,
    /// This. (For tests.)
    Given([u32; 2]),
}

/// None is that large (`D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION`).
const MOST: u32 = 16384;

/// What is wanted: [`Output::Picture`] is 0, [`Output::Screen`] 1, else width and height.
static WANTED: AtomicU64 = AtomicU64::new(0);

/// From the next picture on. (The player's setting.)
pub fn want(output: Output) {
    let packed = match output {
        Output::Picture => 0,
        Output::Screen => 1,
        Output::Given([width, height]) => u64::from(width) << 32 | u64::from(height),
    };
    WANTED.store(packed, Relaxed);
}

pub(super) fn wanted() -> Output {
    match WANTED.load(Relaxed) {
        0 => Output::Picture,
        1 => Output::Screen,
        n => Output::Given([(n >> 32) as u32, n as u32]),
    }
}

impl Output {
    /// The size of the buffers for a `picture` in a window with this `inside`. None: nobody knows that just now, and they stay as they are.
    pub(super) fn size(self, picture: [u32; 2], inside: Option<[u32; 2]>) -> Option<[u32; 2]> {
        let some = |size: [u32; 2]| size.iter().all(|n| (1..=MOST).contains(n)).then_some(size);
        match self {
            Output::Picture => Some(picture),
            Output::Screen => inside.and_then(some),
            Output::Given(size) => some(size),
        }
    }
}

/// A part of a buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    pub(super) at: [u32; 2],
    pub(super) size: [u32; 2],
}

impl Place {
    /// Left, top, width and height, as parts of the buffer, which has `size`.
    pub(super) fn parts(self, size: [u32; 2]) -> [f32; 4] {
        let part = |n: u32, i: usize| n as f32 / size[i].max(1) as f32;
        [part(self.at[0], 0), part(self.at[1], 1), part(self.size[0], 0), part(self.size[1], 1)]
    }
}

/// Where a `picture` lies in buffers of `size`: as large as there is room for, in the middle, in its own shape. If next to nothing would be left
/// beside it (a screen of 1366x768 is not quite 16:9), it fills them.
pub(super) fn place(picture: [u32; 2], size: [u32; 2]) -> Place {
    let [w, h] = picture.map(|n| u64::from(n.max(1)));
    let [across, down] = size.map(u64::from);
    let nearly = |a: u64, all: u64| if all - a <= all / 100 { all } else { a };
    let [width, height] = if w * down > h * across {
        [across, nearly(((h * across + w / 2) / w).clamp(1, down), down)]
    } else {
        [nearly(((w * down + h / 2) / h).clamp(1, across), across), down]
    };
    Place { at: [(across - width) / 2, (down - height) / 2].map(|n| n as u32), size: [width as u32, height as u32] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffers_are_as_large_as_is_wanted_and_stay_when_nobody_knows() {
        let picture = [2560, 1440];
        assert_eq!(Output::Picture.size(picture, Some([3840, 2160])), Some(picture));
        assert_eq!(Output::Screen.size(picture, Some([3840, 2160])), Some([3840, 2160]));
        assert_eq!(Output::Given([800, 600]).size(picture, None), Some([800, 600]));
        // Minimised, or somebody pulls at its edge.
        assert_eq!((Output::Screen.size(picture, None), Output::Screen.size(picture, Some([0, 0]))), (None, None));
        assert_eq!(Output::Given([20_000, 600]).size(picture, None), None);
    }

    #[test]
    fn what_is_wanted_is_kept() {
        let before = wanted();
        for output in [Output::Screen, Output::Given([1920, 1080]), Output::Picture] {
            want(output);
            assert_eq!(wanted(), output);
        }
        want(before);
    }

    #[test]
    fn a_picture_keeps_its_shape_and_lies_in_the_middle() {
        let of = |picture, size| {
            let p = place(picture, size);
            (p.at, p.size)
        };
        let (large, middle, small) = ([3840, 2160], [2560, 1440], [1920, 1080]);
        for (picture, size) in [(middle, large), (large, small), (middle, middle), ([1664, 936], large)] {
            assert_eq!(of(picture, size), ([0, 0], size));
        }
        // Wider screens have room beside it, higher ones above and below.
        assert_eq!(of(middle, [3440, 1440]), ([440, 0], [2560, 1440]));
        assert_eq!(of(large, [5120, 1440]), ([1280, 0], [2560, 1440]));
        assert_eq!(of(middle, [2560, 1600]), ([0, 80], [2560, 1440]));
        assert_eq!(of(middle, [1920, 1200]), ([0, 60], [1920, 1080]));
        assert_eq!(of(middle, [1080, 1920]), ([0, 656], [1080, 608]));
        assert_eq!(place(middle, [2560, 1600]).parts([2560, 1600]), [0.0, 0.05, 1.0, 0.9]);
        assert_eq!(place(large, [5120, 1440]).parts([5120, 1440]), [0.25, 0.0, 0.5, 1.0]);
        // Not quite 16:9.
        assert_eq!(of([1280, 720], [1366, 768]), ([0, 0], [1366, 768]));
        assert_eq!(of([1360, 768], [1366, 768]), ([0, 0], [1366, 768]));
        // Whatever comes, it lies inside and there is some of it.
        for size in [[1, 1], [1, 900], [900, 1], [16384, 2], [3, 16384]] {
            let p = place(large, size);
            assert!((0..2).all(|i| p.size[i] > 0 && p.at[i] + p.size[i] <= size[i]), "{size:?}: {p:?}");
        }
    }
}
