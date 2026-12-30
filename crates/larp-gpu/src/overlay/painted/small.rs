// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) larpcity/larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! The small performance panel: one line in the style of the others, the frame rate (and with frame
//! generation the rate shown), then unless hidden the frame time and the 1 % low.

use super::super::panels::{self, Part};
use super::canvas::{Align, Canvas};
use super::paint::{O_S6_FG, O_S6_LABEL, O_S6_NATIVE, O_S6_WHITE, Snapshot};

/// The reference's height: layouts are drawn for a screen of this many pixels and scaled to the
/// screen's own.
const REF_H: f32 = 941.0;

/// Reference units to pixels for a screen `height` high.
pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

/// The small panel: AMER S6 Edge-Fade Vignette + ms — zero hard box, large green output FPS
/// `90` + smaller warm-yellow native `(45)` + muted `fps` (or yellow `60 fps` when FG is off),
/// plus a thin Capcom Wine accent bar and `11.1 ms` on the sub-row when detail is shown.
pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    let fg_on = s.generation.0 > 1;
    let show_detail = panels::shows(Part::SmallDetail);
    let pad_x = 30.0;
    let pad_top = 15.0;
    let pad_bot = 16.0;
    let total_h = if show_detail {
        pad_top + 68.0 + pad_bot
    } else {
        pad_top + 46.0 + pad_bot
    };
    let h = (total_h * k).ceil() as u32;
    let mut c = Canvas::new((960.0 * k).ceil() as u32, h);
    c.k = k;

    // Row 1: large output FPS + smaller native (in parens) + muted "fps"
    let mut x = pad_x;
    if fg_on {
        x += c.text(x * k, pad_top * k, 37.0 * k, 700, O_S6_FG, 1.0, Align::Left, &format!("{:.0}", s.screen_fps)) / k;
        x += 8.0;
        x += c.text(x * k, (pad_top + 13.5) * k, 21.0 * k, 600, O_S6_NATIVE, 1.0, Align::Left, &format!("({:.0})", s.fps)) / k;
        x += 7.0;
        x += c.text(x * k, (pad_top + 18.0) * k, 17.5 * k, 400, O_S6_LABEL, 1.0, Align::Left, "fps") / k;
    } else {
        x += c.text(x * k, pad_top * k, 37.0 * k, 700, O_S6_NATIVE, 1.0, Align::Left, &format!("{:.0}", s.fps)) / k;
        x += 8.0;
        x += c.text(x * k, (pad_top + 18.0) * k, 17.5 * k, 400, O_S6_LABEL, 1.0, Align::Left, "fps") / k;
    }
    let mut max_x = x;

    // Row 2: thin Capcom Wine accent bar (#da6084) + frametime ms
    if show_detail {
        let sub_y = pad_top + 45.0;
        let bar_x0 = ((pad_x + 1.0) * k).round() as u32;
        let bar_x1 = ((pad_x + 4.5) * k).round().max((bar_x0 + 3) as f32) as u32;
        let bar_y0 = ((sub_y + 2.5) * k).round() as u32;
        let bar_y1 = ((sub_y + 18.5) * k).round().min(h as f32) as u32;
        for yy in bar_y0..bar_y1 {
            for xx in bar_x0..bar_x1.min(c.w) {
                let idx = ((yy * c.w + xx) * 4) as usize;
                c.px[idx] = 218;
                c.px[idx + 1] = 96;
                c.px[idx + 2] = 132;
                c.px[idx + 3] = 240;
            }
        }
        let shown_ms = if fg_on && s.screen_fps > 0.0 {
            1000.0 / s.screen_fps
        } else {
            s.frame_ms
        };
        let mut sx = pad_x + 12.0;
        sx += c.text(sx * k, (sub_y - 0.5) * k, 17.5 * k, 600, O_S6_WHITE, 1.0, Align::Left, &format!("{:.1}", shown_ms)) / k;
        sx += 5.5;
        sx += c.text(sx * k, (sub_y + 2.0) * k, 15.5 * k, 400, O_S6_LABEL, 1.0, Align::Left, "ms") / k;
        max_x = max_x.max(sx);
    }

    let w = (((max_x + pad_x) * k).ceil() as u32).min(c.w);
    let mut out = Canvas::new(w, h);
    out.k = k;
    for row in 0..h {
        let from = (row * c.w * 4) as usize;
        let to = (row * w * 4) as usize;
        out.px[to..to + (w * 4) as usize].copy_from_slice(&c.px[from..from + (w * 4) as usize]);
    }
    out
}
