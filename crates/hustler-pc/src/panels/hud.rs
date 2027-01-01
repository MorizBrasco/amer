// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! AMER F9 Medium Telemetry HUD renderer (`Panel 65%` + `Shadow 40%`).
//!
//! Renders the complete HUD card on the background panel thread (`pc-panels`, every 250 ms) into a
//! premultiplied BGRA buffer using a thread-local supersampled GDI glyph cache (`Bahnschrift
//! SemiBold Condensed` + `Cascadia Mono`/`Consolas`) and analytical SDF primitives (rounded
//! translucent card, soft outer drop shadow, glowing anti-aliased frametime wave, crisp vector
//! icons, dark-backed gradient bars, and 8-way daylight readability halos).
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::figures::Figures;

type Rgb = [u8; 3];

// AMER S6 Daylight-Tuned Palette (high-readability v2).
const C_WHITE: Rgb = [252, 250, 251];  // #FCFAFB
const C_LABEL: Rgb = [234, 227, 231];  // #EAE3E7
const C_MUTED: Rgb = [220, 211, 216];  // #DCD3D8
const C_FG: Rgb = [146, 235, 176];     // #92EBB0
const C_NATIVE: Rgb = [247, 209, 84];  // #F7D154
const C_WINE: Rgb = [229, 107, 143];   // #E56B8F
const C_BAD: Rgb = [251, 77, 106];     // #FB4D6A
const C_BLACK: Rgb = [0, 0, 0];

// Locked Panel & Drop-Shadow parameters (`Panel 65%`, `Shadow 40%`).
const PANEL_ALPHA: f32 = 0.65;
const SHADOW_ALPHA: f32 = 0.40;
const CARD_RADIUS: f32 = 16.0;

// Outer padding around the card to hold the soft drop shadow without clipping.
pub(super) const SHADOW_PAD_L: f32 = 18.0;
pub(super) const SHADOW_PAD_R: f32 = 18.0;
pub(super) const SHADOW_PAD_T: f32 = 14.0;
pub(super) const SHADOW_PAD_B: f32 = 26.0;

const CARD_W: f32 = 440.0;
const PAD_X: f32 = 18.0;
const INSIDE: f32 = CARD_W - 2.0 * PAD_X;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Face {
    Display,
    Ui,
}

impl Face {
    fn names(self) -> &'static [&'static str] {
        match self {
            Face::Display => &["Bahnschrift SemiBold", "Bahnschrift SemiBold Condensed", "Segoe UI"],
            Face::Ui => &["Segoe UI Semibold", "Segoe UI", "Arial"],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
enum Icon {
    Bolt,
    Therm,
    Cpu,
    Gauge,
    Vram,
}

/// Premultiplied RGBA float canvas for clean anti-aliased compositing.
struct Surface {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Surface {
    fn new(w: usize, h: usize) -> Self {
        Self { w, h, px: vec![[0.0; 4]; w * h] }
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, [r, g, b]: Rgb, alpha: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || alpha <= 0.0005 {
            return;
        }
        let a = alpha.min(1.0);
        let inv = 1.0 - a;
        let p = &mut self.px[y as usize * self.w + x as usize];
        p[0] = (f32::from(r) / 255.0) * a + p[0] * inv;
        p[1] = (f32::from(g) / 255.0) * a + p[1] * inv;
        p[2] = (f32::from(b) / 255.0) * a + p[2] * inv;
        p[3] = a + p[3] * inv;
    }

    /// Rounded-rectangle signed distance field (negative inside, positive outside).
    #[inline]
    fn sdf_rrect(px: f32, py: f32, x0: f32, y0: f32, w: f32, h: f32, r: f32) -> f32 {
        let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let qx = (px - cx).abs() - (w * 0.5 - r);
        let qy = (py - cy).abs() - (h * 0.5 - r);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
    }

    /// Draws the locked `Panel 65%` translucent rounded card + `Shadow 40%` clean outer drop shadow.
    fn draw_card_and_shadow(&mut self, x0: f32, y0: f32, w: f32, h: f32, r: f32, k: f32) {
        let sh_dy = 6.0 * k;
        let sh_sigma = 10.5 * k;
        let inv_2s2 = 1.0 / (2.0 * sh_sigma * sh_sigma).max(1.0);
        let inv_w = 1.0 / w.max(1.0);
        let inv_h = 1.0 / h.max(1.0);

        for y in 0..self.h {
            let py = y as f32 + 0.5;
            let fy = ((py - y0) * inv_h).clamp(0.0, 1.0);
            for x in 0..self.w {
                let px = x as f32 + 0.5;
                let d_card = Self::sdf_rrect(px, py, x0, y0, w, h, r);
                let cov_card = (0.5 - d_card).clamp(0.0, 1.0);

                // Clean outer drop shadow (`0 6px 20px rgba(0,0,0,0.40)`), zero dark blob inside card.
                if cov_card < 1.0 {
                    let d_sh = Self::sdf_rrect(px, py - sh_dy, x0, y0, w, h, r);
                    let outside_card = 1.0 - cov_card;
                    let dist = d_sh.max(0.0);
                    let max_d = 18.0 * k;
                    if dist < max_d {
                        let edge_fade = 1.0 - (dist / max_d);
                        let a_sh = SHADOW_ALPHA * (-(dist * dist) * inv_2s2).exp() * edge_fade * outside_card;
                        if a_sh > 0.002 {
                            self.blend(x as i32, y as i32, C_BLACK, a_sh);
                        }
                    }
                }

                // Translucent diagonal-gradient dark card (`rgba(11,12,16,0.65) -> rgba(13,15,20,0.55)`).
                if cov_card > 0.0 {
                    let fx = ((px - x0) * inv_w).clamp(0.0, 1.0);
                    let t = (0.34 * fx + 0.94 * fy).clamp(0.0, 1.0);
                    let cr = (11.0 + 2.0 * t).round() as u8;
                    let cg = (12.0 + 3.0 * t).round() as u8;
                    let cb = (16.0 + 4.0 * t).round() as u8;
                    let a_card = PANEL_ALPHA * (1.0 - 0.16 * t) * cov_card;
                    self.blend(x as i32, y as i32, [cr, cg, cb], a_card);

                    // Subtle 1px inner rim `rgba(255, 255, 255, 0.08)`.
                    let bw = (1.0 * k).max(1.0);
                    if d_card > -(bw + 0.75) {
                        let rim_inner = ((d_card + bw + 0.5).clamp(0.0, 1.0)) * cov_card;
                        if rim_inner > 0.0 {
                            self.blend(x as i32, y as i32, [255, 255, 255], 0.08 * rim_inner);
                        }
                    }
                }
            }
        }
    }

    fn fill_rrect(&mut self, x0: f32, y0: f32, w: f32, h: f32, r: f32, col: Rgb, alpha: f32) {
        if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
            return;
        }
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = ((x0 + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y0 + h).ceil() as i32 + 1).min(self.h as i32);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - Self::sdf_rrect(px, py, x0, y0, w, h, r)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, col, alpha * cov);
                }
            }
        }
    }

    fn fill_rrect_hgrad(
        &mut self,
        x0: f32,
        y0: f32,
        w: f32,
        h: f32,
        r: f32,
        col: Rgb,
        alpha_l: f32,
        alpha_r: f32,
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let ix0 = (x0.floor() as i32 - 1).max(0);
        let iy0 = (y0.floor() as i32 - 1).max(0);
        let ix1 = ((x0 + w).ceil() as i32 + 1).min(self.w as i32);
        let iy1 = ((y0 + h).ceil() as i32 + 1).min(self.h as i32);
        let inv_w = 1.0 / w.max(1.0);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let cov = (0.5 - Self::sdf_rrect(px, py, x0, y0, w, h, r)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let t = ((px - x0) * inv_w).clamp(0.0, 1.0);
                    let a = alpha_l + (alpha_r - alpha_l) * t;
                    self.blend(x, y, col, a * cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, col: Rgb, alpha: f32) {
        let ix0 = ((cx - radius - 1.5).floor() as i32).max(0);
        let iy0 = ((cy - radius - 1.5).floor() as i32).max(0);
        let ix1 = ((cx + radius + 1.5).ceil() as i32).min(self.w as i32);
        let iy1 = ((cy + radius + 1.5).ceil() as i32).min(self.h as i32);
        for y in iy0..iy1 {
            let dy = y as f32 + 0.5 - cy;
            for x in ix0..ix1 {
                let dx = x as f32 + 0.5 - cx;
                let cov = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, col, alpha * cov);
                }
            }
        }
    }

    fn glow_circle(&mut self, cx: f32, cy: f32, radius: f32, col: Rgb, peak_alpha: f32) {
        let ix0 = ((cx - radius).floor() as i32).max(0);
        let iy0 = ((cy - radius).floor() as i32).max(0);
        let ix1 = ((cx + radius).ceil() as i32).min(self.w as i32);
        let iy1 = ((cy + radius).ceil() as i32).min(self.h as i32);
        let inv_r = 1.0 / radius.max(1.0);
        for y in iy0..iy1 {
            let dy = y as f32 + 0.5 - cy;
            for x in ix0..ix1 {
                let dx = x as f32 + 0.5 - cx;
                let d = dx.hypot(dy) * inv_r;
                if d < 1.0 {
                    let fall = (1.0 - d) * (1.0 - d);
                    self.blend(x, y, col, peak_alpha * fall);
                }
            }
        }
    }

    /// Wine vertical pill with soft colored glow (Header accent).
    fn glow_pill(&mut self, x0: f32, y0: f32, w: f32, h: f32, col: Rgb, k: f32) {
        let spread = 9.0 * k;
        let ix0 = ((x0 - spread).floor() as i32).max(0);
        let iy0 = ((y0 - spread).floor() as i32).max(0);
        let ix1 = ((x0 + w + spread).ceil() as i32).min(self.w as i32);
        let iy1 = ((y0 + h + spread).ceil() as i32).min(self.h as i32);
        let r = w * 0.5;
        let inv_s = 1.0 / spread.max(1.0);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let d = Self::sdf_rrect(px, py, x0, y0, w, h, r);
                if d > 0.0 && d < spread {
                    let fall = (1.0 - d * inv_s).powi(2);
                    self.blend(x, y, col, 0.36 * fall);
                }
            }
        }
        self.fill_rrect(x0, y0, w, h, r, col, 1.0);
    }

    /// Gradient hairline divider (`.s6-hair`).
    fn gradient_hairline(&mut self, x0: f32, y0: f32, w: f32, h: f32, strong_wine: bool) {
        let ix0 = (x0.floor() as i32).max(0);
        let ix1 = ((x0 + w).ceil() as i32).min(self.w as i32);
        let iy0 = (y0.round() as i32).max(0);
        let iy1 = (iy0 + (h.round() as i32).max(1)).min(self.h as i32);
        let inv_w = 1.0 / w.max(1.0);
        let mid_stop = if strong_wine { 0.45 } else { 0.58 };
        let a0 = if strong_wine { 0.92 } else { 0.78 };
        let a_mid = if strong_wine { 0.45 } else { 0.35 };
        for x in ix0..ix1 {
            let t = ((x as f32 + 0.5 - x0) * inv_w).clamp(0.0, 1.0);
            let (col, a) = if t < mid_stop {
                let u = t / mid_stop;
                let lerp = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * u).round() as u8;
                ([lerp(C_WINE[0], C_LABEL[0]), lerp(C_WINE[1], C_LABEL[1]), lerp(C_WINE[2], C_LABEL[2])], a0 + (a_mid - a0) * u)
            } else {
                let u = (t - mid_stop) / (1.0 - mid_stop);
                (C_LABEL, a_mid * (1.0 - u))
            };
            for y in iy0..iy1 {
                self.blend(x, y, col, a);
            }
        }
    }

    /// Dark-backed rounded progress bar with subtle white rim & gradient fill (`.bar-track`).
    fn progress_bar(&mut self, x0: f32, y0: f32, w: f32, h: f32, frac: f32, col: Rgb, k: f32, grad: bool) {
        let r = h * 0.5;
        // Subtle 1px drop under track for contrast on bright backgrounds.
        self.fill_rrect(x0, y0 + 1.0 * k, w, h, r, C_BLACK, 0.55);
        // Subtle white outer rim.
        let rim = (0.6 * k).max(0.5);
        self.fill_rrect(x0 - rim, y0 - rim, w + 2.0 * rim, h + 2.0 * rim, r + rim, [255, 255, 255], 0.16);
        // Dark backing track `rgba(6,7,10,0.68)`.
        self.fill_rrect(x0, y0, w, h, r, [6, 7, 10], 0.72);
        // Fill bar.
        let fw = (w * frac.clamp(0.0, 1.0)).max(0.0);
        if fw > 0.5 {
            if grad {
                self.fill_rrect_hgrad(x0, y0, fw, h, r, col, 0.58, 1.0);
            } else {
                self.fill_rrect(x0, y0, fw, h, r, col, 0.98);
            }
        }
    }

    /// Anti-aliased line segment using exact point-to-segment distance.
    fn stroke_seg(&mut self, ax: f32, ay: f32, bx: f32, by: f32, half_w: f32, col: Rgb, alpha: f32) {
        let pad = half_w + 1.2;
        let ix0 = (ax.min(bx) - pad).floor().max(0.0) as i32;
        let iy0 = (ay.min(by) - pad).floor().max(0.0) as i32;
        let ix1 = ((ax.max(bx) + pad).ceil() as i32).min(self.w as i32);
        let iy1 = ((ay.max(by) + pad).ceil() as i32).min(self.h as i32);
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in iy0..iy1 {
            let py = y as f32 + 0.5;
            for x in ix0..ix1 {
                let px = x as f32 + 0.5;
                let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
                let dist = (px - (ax + dx * t)).hypot(py - (ay + dy * t));
                let cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, col, alpha * cov);
                }
            }
        }
    }

    /// Crisp vector mini-icons (9x9 ref px) for Trio Power & Thermal headers.
    fn draw_icon(&mut self, icon: Icon, x0: f32, y0: f32, size: f32, col: Rgb) {
        let s = size / 24.0;
        let hw = (1.35 * s).max(0.55);
        let pt = |ux: f32, uy: f32| (x0 + ux * s, y0 + uy * s);
        match icon {
            Icon::Bolt => {
                // Lightning bolt matching SVG `13,2 -> 3,14 -> 12,14 -> 11,22 -> 21,10 -> 12,10 -> 13,2`
                let pts = [(13.0, 2.0), (4.0, 13.5), (12.0, 13.5), (11.0, 22.0), (20.0, 10.5), (12.0, 10.5), (13.0, 2.0)];
                for w in pts.windows(2) {
                    let (a, b) = (pt(w[0].0, w[0].1), pt(w[1].0, w[1].1));
                    self.stroke_seg(a.0, a.1, b.0, b.1, hw, col, 0.96);
                }
            }
            Icon::Therm => {
                // Thermometer stem + bulb
                let (t, b) = (pt(12.0, 3.0), pt(12.0, 16.0));
                self.stroke_seg(t.0, t.1, b.0, b.1, hw * 1.15, col, 0.95);
                let (cx, cy) = pt(12.0, 18.0);
                self.fill_circle(cx, cy, 4.2 * s, col, 0.98);
            }
            Icon::Cpu => {
                // Outer chip frame + inner core square
                let (ax, ay) = pt(4.0, 4.0);
                let (bx, by) = pt(20.0, 20.0);
                self.stroke_seg(ax, ay, bx, ay, hw, col, 0.95);
                self.stroke_seg(bx, ay, bx, by, hw, col, 0.95);
                self.stroke_seg(bx, by, ax, by, hw, col, 0.95);
                self.stroke_seg(ax, by, ax, ay, hw, col, 0.95);
                let (ix, iy) = pt(9.0, 9.0);
                self.fill_rrect(ix, iy, 6.0 * s, 6.0 * s, 1.0 * s, col, 0.92);
            }
            Icon::Gauge => {
                let (cx, cy) = pt(12.0, 14.0);
                self.fill_circle(cx, cy, 2.4 * s, col, 0.95);
                let (nx, ny) = pt(18.5, 7.5);
                self.stroke_seg(cx, cy, nx, ny, hw, col, 0.95);
                let (lx, ly) = pt(4.0, 16.0);
                let (rx, ry) = pt(20.0, 16.0);
                self.stroke_seg(lx, ly, cx, pt(12.0, 4.0).1, hw * 0.8, col, 0.72);
                self.stroke_seg(rx, ry, cx, pt(12.0, 4.0).1, hw * 0.8, col, 0.72);
            }
            Icon::Vram => {
                let (ax, ay) = pt(3.5, 6.0);
                let (bx, by) = pt(20.5, 18.0);
                self.stroke_seg(ax, ay, bx, ay, hw, col, 0.95);
                self.stroke_seg(bx, ay, bx, by, hw, col, 0.95);
                self.stroke_seg(bx, by, ax, by, hw, col, 0.95);
                self.stroke_seg(ax, by, ax, ay, hw, col, 0.95);
                self.fill_rrect(x0 + 7.0 * s, y0 + 9.5 * s, 4.0 * s, 5.0 * s, 0.8 * s, col, 0.90);
                self.fill_rrect(x0 + 13.0 * s, y0 + 9.5 * s, 4.0 * s, 5.0 * s, 0.8 * s, col, 0.90);
            }
        }
    }

    /// Anti-aliased glowing frametime waveform with dashed reference lines, vertical gradient fill,
    /// dark backing stroke for daylight readability, horizontal edge fade, and live right-edge dot.
    fn draw_wave(&mut self, x0: f32, y0: f32, w: f32, h: f32, samples: &[f32], col: Rgb, k: f32) {
        let mut vals: Vec<f32> = if samples.len() >= 2 {
            let take = samples.len().min(64);
            samples[samples.len() - take..].to_vec()
        } else if samples.len() == 1 {
            vec![samples[0]; 16]
        } else {
            vec![16.67; 16]
        };
        if vals.len() < 16 {
            let first = vals[0];
            let pad = 16 - vals.len();
            let mut padded = vec![first; pad];
            padded.extend_from_slice(&vals);
            vals = padded;
        }
        let max_v = vals.iter().copied().fold(36.0f32, f32::max) * 1.15;
        let pad_top = 4.0 * k;
        let pad_bot = 3.5 * k;
        let usable_h = (h - pad_top - pad_bot).max(4.0);
        let usable_w = (w - 6.0 * k).max(4.0);
        let n = vals.len();
        let pts: Vec<[f32; 2]> = vals
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let fx = i as f32 / (n - 1).max(1) as f32;
                let px = x0 + 1.5 * k + fx * usable_w;
                let py = y0 + h - pad_bot - (v / max_v).clamp(0.0, 1.0) * usable_h;
                [px, py]
            })
            .collect();

        // 1. Dashed reference lines (33.33 ms = 30 FPS, 16.67 ms = 60 FPS).
        let dash = (4.0 * k).max(2.0);
        let period = (10.0 * k).max(5.0);
        for ref_ms in [33.33f32, 16.67] {
            let ry = y0 + h - pad_bot - (ref_ms / max_v).clamp(0.0, 1.0) * usable_h;
            if ry > y0 + 2.0 * k && ry < y0 + h - 2.0 * k {
                let iy = ry.round() as i32;
                let ix0 = x0.floor() as i32;
                let ix1 = (x0 + w).ceil() as i32;
                for x in ix0..ix1 {
                    let phase = (x as f32 - x0).rem_euclid(period);
                    if phase < dash {
                        let edge_fade = Self::wave_hfade((x as f32 - x0) / w.max(1.0));
                        self.blend(x, iy, [255, 255, 255], 0.24 * edge_fade);
                    }
                }
            }
        }

        // 2. Per-pixel SDF area fill + dark backing stroke + colored glow + crisp polyline.
        let ix0 = (x0.floor() as i32).max(0);
        let ix1 = ((x0 + w).ceil() as i32).min(self.w as i32);
        let iy0 = (y0.floor() as i32).max(0);
        let iy1 = ((y0 + h).ceil() as i32).min(self.h as i32);
        let r_back = 2.65 * k;
        let r_glow = 4.2 * k;
        let r_line = 1.55 * k;
        let search_x = r_glow + 2.0;

        // Precompute segment X bounds for fast O(1) per-column culling.
        let segs: Vec<([f32; 2], [f32; 2], f32, f32)> = pts
            .windows(2)
            .map(|s| (s[0], s[1], s[0][0] - search_x, s[1][0] + search_x))
            .collect();

        for x in ix0..ix1 {
            let px = x as f32 + 0.5;
            let fx_all = ((px - x0) / w.max(1.0)).clamp(0.0, 1.0);
            let hfade = Self::wave_hfade(fx_all);
            if hfade <= 0.002 {
                continue;
            }
            // Curve Y at this X for vertical gradient area fill.
            let mut curve_y = None;
            for &(a, b, _, _) in &segs {
                if px >= a[0] && px <= b[0] {
                    let t = ((px - a[0]) / (b[0] - a[0]).max(1e-5)).clamp(0.0, 1.0);
                    curve_y = Some(a[1] + (b[1] - a[1]) * t);
                    break;
                }
            }
            for y in iy0..iy1 {
                let py = y as f32 + 0.5;
                // Area gradient fill beneath the waveform.
                if let Some(cy) = curve_y {
                    if py >= cy {
                        let fy = ((py - y0) / h.max(1.0)).clamp(0.0, 1.0);
                        let fill_a = if fy < 0.75 {
                            0.46 + (0.11 - 0.46) * (fy / 0.75)
                        } else {
                            0.11 * (1.0 - (fy - 0.75) / 0.25)
                        };
                        self.blend(x, y, col, fill_a * hfade);
                    }
                }
                // Minimum distance to nearby polyline segments.
                let mut d_min = f32::MAX;
                for &(a, b, sx0, sx1) in &segs {
                    if px < sx0 || px > sx1 {
                        continue;
                    }
                    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                    let len2 = (dx * dx + dy * dy).max(1e-6);
                    let t = (((px - a[0]) * dx + (py - a[1]) * dy) / len2).clamp(0.0, 1.0);
                    let dist = (px - (a[0] + dx * t)).hypot(py - (a[1] + dy * t));
                    if dist < d_min {
                        d_min = dist;
                    }
                }
                if d_min < r_glow + 1.0 {
                    // Dark backing stroke for daylight legibility.
                    let back_cov = (r_back + 0.5 - d_min).clamp(0.0, 1.0);
                    if back_cov > 0.0 {
                        self.blend(x, y, C_BLACK, 0.76 * back_cov * hfade);
                    }
                    // Colored outer glow.
                    if d_min < r_glow {
                        let g_fall = (1.0 - d_min / r_glow).powi(2);
                        self.blend(x, y, col, 0.36 * g_fall * hfade);
                    }
                    // Crisp colored core stroke.
                    let line_cov = (r_line + 0.5 - d_min).clamp(0.0, 1.0);
                    if line_cov > 0.0 {
                        self.blend(x, y, col, line_cov * hfade);
                    }
                }
            }
        }

        // 3. Live indicator dot on the rightmost point (outer glow + dark ring + crisp white core).
        if let Some(&[lx, ly]) = pts.last() {
            self.glow_circle(lx, ly, 6.0 * k, col, 0.45);
            self.fill_circle(lx, ly, 3.0 * k, C_BLACK, 0.84);
            self.fill_circle(lx, ly, 2.0 * k, [255, 255, 255], 1.0);
        }
    }

    #[inline]
    fn wave_hfade(t: f32) -> f32 {
        if t < 0.09 {
            (t / 0.09).clamp(0.0, 1.0)
        } else if t > 0.95 {
            1.0 - 0.55 * ((t - 0.95) / 0.05).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    /// Measures cached supersampled GDI text width in pixels without drawing.
    fn measure_text(size: f32, weight: i32, face: Face, tracking: f32, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        GDI_CACHE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let gdi = borrow.get_or_insert_with(GdiCache::new);
            gdi.render(face, size, weight, tracking, text).map_or(0.0, |m| m.0 as f32)
        })
    }

    /// Supersampled GDI text with clean daylight readability shadow. Returns drawn width in pixels.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        x: f32,
        y: f32,
        size: f32,
        weight: i32,
        face: Face,
        tracking: f32,
        col: Rgb,
        alpha: f32,
        align: Align,
        text: &str,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let Some(mask) = GDI_CACHE.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let gdi = borrow.get_or_insert_with(GdiCache::new);
            gdi.render(face, size, weight, tracking, text)
        }) else {
            return 0.0;
        };
        let (gw, gh, buf) = (mask.0, mask.1, &mask.2);
        let x0 = match align {
            Align::Left => x,
            Align::Center => x - gw as f32 * 0.5,
            Align::Right => x - gw as f32,
        }
        .round() as i32;
        let y0 = y.round() as i32;
        let off = (size / 22.0).round().clamp(1.0, 2.0) as i32;

        // Clean high-contrast shadow (subtle side outline + grounded bottom shadow) + crisp foreground.
        let side_a = if size <= 17.0 { 0.36 * alpha } else { 0.52 * alpha };
        let drop_a = if size <= 17.0 { 0.78 * alpha } else { 0.86 * alpha };
        let passes: [(i32, i32, Rgb, f32); 5] = [
            (-off, 0, C_BLACK, side_a),
            (off, 0, C_BLACK, side_a),
            (0, off, C_BLACK, drop_a),
            (off, off, C_BLACK, drop_a * 0.82),
            (0, 0, col, alpha),
        ];
        for (dx, dy, c, a) in passes {
            for yy in 0..gh {
                let row = &buf[(yy * gw) as usize..((yy + 1) * gw) as usize];
                for xx in 0..gw {
                    let m = row[xx as usize];
                    if m > 0 {
                        self.blend(x0 + xx as i32 + dx, y0 + yy as i32 + dy, c, a * (f32::from(m) / 255.0));
                    }
                }
            }
        }
        gw as f32
    }

    /// Exports premultiplied BGRA u32 buffer for `hustler-pc`'s `Pane::texels`.
    fn into_bgra_u32(self) -> Vec<u32> {
        self.px
            .into_iter()
            .map(|p| {
                let a = (p[3] * 255.0).round().clamp(0.0, 255.0) as u32;
                let r = (p[0] * 255.0).round().clamp(0.0, 255.0) as u32;
                let g = (p[1] * 255.0).round().clamp(0.0, 255.0) as u32;
                let b = (p[2] * 255.0).round().clamp(0.0, 255.0) as u32;
                (a << 24) | (r << 16) | (g << 8) | b
            })
            .collect()
    }
}

// ================================================================================================
// Thread-Local Supersampled GDI Glyph Cache (Zero per-frame DC/Font Churn)
// ================================================================================================

thread_local! {
    static GDI_CACHE: RefCell<Option<GdiCache>> = const { RefCell::new(None) };
}

type GlyphEntry = Rc<(u32, u32, Vec<u8>)>;

struct GdiCache {
    dc: windows_sys::Win32::Graphics::Gdi::HDC,
    bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    bits: *mut u8,
    bw: u32,
    bh: u32,
    resolved: HashMap<Face, &'static str>,
    fonts: HashMap<(&'static str, u32, i32), windows_sys::Win32::Graphics::Gdi::HFONT>,
    cache: HashMap<(Face, u32, i32, i32, String), GlyphEntry>,
}

impl Drop for GdiCache {
    fn drop(&mut self) {
        use windows_sys::Win32::Graphics::Gdi::{DeleteDC, DeleteObject};
        // SAFETY: DC deleted before bitmap and fonts; none used after drop.
        unsafe {
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            for &font in self.fonts.values() {
                DeleteObject(font);
            }
        }
    }
}

impl GdiCache {
    fn new() -> Self {
        use windows_sys::Win32::Graphics::Gdi::*;
        let (bw, bh) = (2048u32, 320u32);
        // SAFETY: memory DC and 32-bit top-down DIB owned for thread lifetime.
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = bw as i32;
            bi.bmiHeader.biHeight = -(bh as i32);
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if !dc.is_null() && !bitmap.is_null() {
                SelectObject(dc, bitmap);
                SetBkMode(dc, TRANSPARENT as i32);
                SetTextColor(dc, 0x00FF_FFFF);
            }
            Self {
                dc,
                bitmap,
                bits: bits.cast(),
                bw,
                bh,
                resolved: HashMap::new(),
                fonts: HashMap::new(),
                cache: HashMap::new(),
            }
        }
    }

    fn resolve_face(&mut self, face: Face) -> &'static str {
        if let Some(&name) = self.resolved.get(&face) {
            return name;
        }
        use windows_sys::Win32::Graphics::Gdi::GetTextFaceW;
        let mut picked = *face.names().last().unwrap_or(&"Segoe UI");
        for &candidate in face.names() {
            self.select_font(candidate, 24, 600);
            let mut buf = [0u16; 64];
            // SAFETY: valid DC and buffer.
            let n = unsafe { GetTextFaceW(self.dc, buf.len() as i32, buf.as_mut_ptr()) };
            let got = String::from_utf16_lossy(&buf[..(n.max(0) as usize).min(buf.len())]);
            if got.trim_end_matches('\0').eq_ignore_ascii_case(candidate) {
                picked = candidate;
                break;
            }
        }
        self.resolved.insert(face, picked);
        picked
    }

    fn select_font(&mut self, family: &'static str, px_height: u32, weight: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        let key = (family, px_height.max(1), weight);
        let font = *self.fonts.entry(key).or_insert_with(|| {
            let wide: Vec<u16> = family.encode_utf16().chain([0]).collect();
            // SAFETY: valid NUL-terminated UTF-16 family name.
            unsafe {
                CreateFontW(
                    -(key.1 as i32),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    u32::from(DEFAULT_CHARSET),
                    u32::from(OUT_TT_PRECIS),
                    u32::from(CLIP_DEFAULT_PRECIS),
                    u32::from(ANTIALIASED_QUALITY),
                    u32::from(DEFAULT_PITCH),
                    wide.as_ptr(),
                )
            }
        });
        // SAFETY: valid DC and owned HFONT.
        unsafe { SelectObject(self.dc, font) };
    }

    fn render(&mut self, face: Face, size: f32, weight: i32, tracking: f32, text: &str) -> Option<GlyphEntry> {
        if self.dc.is_null() || self.bits.is_null() || text.is_empty() {
            return None;
        }
        let key = (face, (size * 4.0).round() as u32, weight, (tracking * 4.0).round() as i32, text.to_owned());
        if let Some(hit) = self.cache.get(&key) {
            return Some(hit.clone());
        }
        if self.cache.len() > 2048 {
            self.cache.clear();
        }

        let family = self.resolve_face(face);
        // 2x supersample on body/UI text preserves crisp stems without 3x box-filter softening.
        let times = if size <= 20.0 {
            2
        } else {
            (self.bh / (size.round().max(1.0) as u32 * 2)).clamp(1, 3)
        };
        let hi_size = (size * times as f32).round().max(2.0) as u32;
        self.select_font(family, hi_size, weight);

        let wide: Vec<u16> = text.encode_utf16().collect();
        let extra = (tracking * times as f32).round() as i32;
        use windows_sys::Win32::Graphics::Gdi::*;

        // SAFETY: writes strictly inside our `bw x bh` DIB bounds.
        unsafe {
            let mut places: Vec<i32> = Vec::with_capacity(wide.len());
            let mut total_w: i32 = 0;
            let mut max_h: i32 = hi_size as i32;
            let mut sz = windows_sys::Win32::Foundation::SIZE::default();

            if extra == 0 {
                GetTextExtentPoint32W(self.dc, wide.as_ptr(), wide.len() as i32, &mut sz);
                total_w = sz.cx.max(1);
                max_h = sz.cy.max(1);
            } else {
                for (i, &unit) in wide.iter().enumerate() {
                    GetTextExtentPoint32W(self.dc, &unit, 1, &mut sz);
                    places.push(total_w);
                    total_w += sz.cx.max(1);
                    if i + 1 < wide.len() {
                        total_w += extra;
                    }
                    max_h = max_h.max(sz.cy);
                }
            }

            let w = ((total_w.max(1) as u32).div_ceil(times) + 2).min(self.bw / times);
            let h = ((max_h.max(1) as u32).div_ceil(times) + 2).min(self.bh / times);
            let (lw, lh) = (w * times, h * times);
            for row in 0..lh {
                std::ptr::write_bytes(self.bits.add((row * self.bw * 4) as usize), 0, (lw * 4) as usize);
            }
            if extra == 0 {
                TextOutW(self.dc, 0, 0, wide.as_ptr(), wide.len() as i32);
            } else {
                for (&unit, &at) in wide.iter().zip(&places) {
                    TextOutW(self.dc, at, 0, &unit, 1);
                }
            }
            GdiFlush();

            let mut sum = vec![0u32; (w * h) as usize];
            for row in 0..lh {
                let dst_row = (row / times) * w;
                let src_row = row * self.bw;
                for col in 0..lw {
                    let p = self.bits.add(((src_row + col) * 4) as usize);
                    let cov = (*p).max(*p.add(1)).max(*p.add(2));
                    sum[(dst_row + col / times) as usize] += u32::from(cov);
                }
            }
            let whole = (times * times * 255) as f32;
            let mask: Vec<u8> = sum
                .into_iter()
                .map(|v| ((v as f32 / whole).powf(0.70) * 255.0).round().clamp(0.0, 255.0) as u8)
                .collect();

            let entry = Rc::new((w, h, mask));
            self.cache.insert(key, entry.clone());
            Some(entry)
        }
    }
}

// ================================================================================================
// High-Level Layout matching `amer_telemetry_hud_final_design` (Panel 65% + Shadow 40%)
// ================================================================================================

fn temp_col(t: f32, hot: f32, warm: f32) -> Rgb {
    if t >= hot {
        C_BAD
    } else if t >= warm {
        C_NATIVE
    } else {
        C_FG
    }
}

fn fg_title(name: &str, mult: Option<f32>) -> (String, bool) {
    let Some(m) = mult.filter(|&m| m > 1.1) else {
        return ("NATIVE".into(), false);
    };
    let x = m.round().max(2.0) as u32;
    let title = match name {
        "XeSS" => format!("XeSS FG {x}x"),
        "DLSS" if x >= 3 => format!("DLSS 4 MFG {x}x"),
        "DLSS" => "DLSS 3 FG".into(),
        "FSR" => "FSR 3 FG".into(),
        "MVFG" => format!("MVFG {x}x"),
        "" => format!("FG {x}x"),
        other => format!("{other} {x}x"),
    };
    (title, true)
}

fn compact_ram_spec(raw: &str) -> String {
    raw.trim().strip_suffix(" RAM").unwrap_or(raw.trim()).to_owned()
}

fn gb(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// Computes the pixel scale `k` for a screen `height` and user `panel_scale`.
pub(super) fn hud_scale(picture: [u32; 2], scale: f32) -> f32 {
    let h_scale = (picture[1] as f32 / 1080.0).max(0.55) * scale;
    let max_w = (picture[0] as f32 * 0.92) / (CARD_W + SHADOW_PAD_L + SHADOW_PAD_R);
    let max_h = (picture[1] as f32 * 0.92) / 510.0;
    h_scale.min(max_w).min(max_h).max(0.45)
}

/// Paints the F9 Medium Telemetry HUD into premultiplied BGRA texels for `Pane`.
pub(super) fn paint_medium(f: &Figures, picture: [u32; 2], scale: f32) -> ([u32; 2], Vec<u32>) {
    let k = hud_scale(picture, scale);
    let surface = render_surface(f, k);
    let size = [surface.w as u32, surface.h as u32];
    (size, surface.into_bgra_u32())
}

fn render_surface(f: &Figures, k: f32) -> Surface {
    let has_gpu_bar = f.card.is_some();
    let has_vram_bar = f.card_memory.is_some();
    let has_cpu_bar = f.processor.is_some();
    let has_ram_bar = f.memory.is_some();
    let has_shaders = f.waiting > 0;
    let has_hw_section = has_gpu_bar || has_vram_bar || has_cpu_bar || has_ram_bar || has_shaders;

    // Pre-calculate exact reference height so card fits tightly with zero slack.
    let mut card_h = 15.0; // top pad
    card_h += 42.0; // clean header (`AMER` + 2-line rig specs, no filler subtitle)
    card_h += 1.0 + 10.0; // wine divider + gap
    card_h += 74.0; // hero FPS + NATIVE/FG badge
    card_h += 4.0 + 40.0 + 11.0; // wave (no filler label) + gap
    card_h += 58.0; // Trio Power & Thermal
    if has_hw_section {
        card_h += 17.0; // hairline + vertical margins
        if has_gpu_bar {
            card_h += 24.0;
        }
        if has_vram_bar {
            card_h += 24.0;
        }
        if has_cpu_bar {
            card_h += 24.0;
        }
        if has_ram_bar {
            card_h += 22.0;
        }
        if has_shaders {
            card_h += 22.0;
        }
    }
    card_h += 17.0; // hairline + margins
    card_h += 40.0; // percentiles footer
    card_h += 15.0; // bottom pad

    let total_w = ((CARD_W + SHADOW_PAD_L + SHADOW_PAD_R) * k).ceil().clamp(64.0, 4096.0) as usize;
    let total_h = ((card_h + SHADOW_PAD_T + SHADOW_PAD_B) * k).ceil().clamp(64.0, 4096.0) as usize;
    let mut s = Surface::new(total_w, total_h);

    let ox = SHADOW_PAD_L;
    let oy = SHADOW_PAD_T;
    let lx = ox + PAD_X;
    let rx = ox + CARD_W - PAD_X;

    // 0. Card background (`Panel 65%`) + Clean subtle drop shadow (`Shadow 40%`).
    s.draw_card_and_shadow(ox * k, oy * k, CARD_W * k, card_h * k, CARD_RADIUS * k, k);

    let mut y = oy + 15.0;

    // 1. Clean Header: Wine glow pill + `AMER` left (no filler subtitle), 2-line crisp specs right.
    s.glow_pill(lx * k, (y + 2.0) * k, 4.5 * k, 34.0 * k, C_WINE, k);
    s.text((lx + 13.0) * k, (y - 2.0) * k, 36.0 * k, 700, Face::Display, 4.5 * k, C_WHITE, 1.0, Align::Left, "AMER");

    let spec_line1 = match (f.specs[0].is_empty(), f.specs[2].is_empty()) {
        (false, false) => format!("{} · {}", f.specs[0], compact_ram_spec(&f.specs[2])),
        (false, true) => f.specs[0].clone(),
        (true, false) => f.specs[2].clone(),
        (true, true) => String::new(),
    };
    if !spec_line1.is_empty() {
        s.text(rx * k, (y + 1.0) * k, 15.0 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Right, &spec_line1);
    }
    if !f.specs[1].is_empty() {
        s.text(rx * k, (y + 20.0) * k, 14.5 * k, 600, Face::Ui, 0.0, C_LABEL, 0.98, Align::Right, &f.specs[1]);
    }
    y += 42.0;

    // Header gradient divider.
    s.gradient_hairline(lx * k, y * k, INSIDE * k, (1.0 * k).max(1.0), true);
    y += 11.0;

    // 2. Hero Row: Big FPS + ms/clock left | Clean `NATIVE` or `XeSS FG 2x` badge right.
    let (fg_label, fg_on) = fg_title(f.fg_name, f.shown);
    let fg_col = if fg_on { C_FG } else { C_NATIVE };
    let real_fps = f.frame.filter(|&ms| ms > 0.0).map(|ms| 1000.0 / ms);
    let shown_fps = if fg_on {
        real_fps.zip(f.shown).map(|(r, m)| r * m)
    } else {
        real_fps
    };
    let add_fps = match (shown_fps, real_fps) {
        (Some(sh), Some(re)) if fg_on => (sh - re).max(0.0),
        _ => 0.0,
    };
    let shown_ms = shown_fps.filter(|&r| r > 0.0).map(|r| 1000.0 / r).or(f.frame);

    let big_txt = shown_fps.map_or("--".into(), |v| format!("{v:.0}"));
    let mut fx = lx;
    fx += s.text(fx * k, (y - 6.0) * k, 56.0 * k, 700, Face::Display, 0.0, fg_col, 1.0, Align::Left, &big_txt) / k;
    if fg_on {
        let base_txt = real_fps.map_or("(-)".into(), |v| format!("({v:.0})"));
        fx += 6.0;
        fx += s.text(fx * k, (y + 18.0) * k, 27.0 * k, 700, Face::Display, 0.0, C_NATIVE, 1.0, Align::Left, &base_txt) / k;
    }
    fx += 6.0;
    s.text(fx * k, (y + 28.0) * k, 16.0 * k, 700, Face::Ui, 0.4 * k, C_LABEL, 0.98, Align::Left, "FPS");

    // Hero sub-row: Wine tick + frametime ms + GPU MHz (or base ms).
    let sub_y = y + 51.0;
    s.fill_rrect(lx * k, (sub_y + 3.0) * k, 3.5 * k, 13.0 * k, 1.2 * k, C_WINE, 0.98);
    let ms_val = shown_ms.map_or("-".into(), |v| format!("{v:.1}"));
    let mut sx = lx + 9.5;
    sx += s.text(sx * k, sub_y * k, 16.5 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Left, &ms_val) / k;
    let ms_suffix = if let Some(clk) = f.gpu_clock_mhz {
        format!(" ms · {clk} MHz")
    } else if fg_on {
        if let Some(base_ms) = f.frame {
            format!(" ms · base {base_ms:.1}")
        } else {
            " ms".into()
        }
    } else {
        " ms".into()
    };
    s.text(sx * k, (sub_y + 0.5) * k, 15.5 * k, 600, Face::Ui, 0.0, C_LABEL, 0.98, Align::Left, &ms_suffix);

    // Hero Right: 3px left accent bar + glowing status dot + `NATIVE` / `XeSS FG 2x` (+ gen fps only when FG ON).
    let title_y = if fg_on { y + 10.0 } else { y + 18.0 };
    let w_title = s.text(rx * k, title_y * k, 25.0 * k, 700, Face::Display, 0.5 * k, fg_col, 1.0, Align::Right, &fg_label) / k;
    let dot_cx = rx - w_title - 11.0;
    let dot_cy = title_y + 13.0;
    s.glow_circle(dot_cx * k, dot_cy * k, 8.0 * k, fg_col, 0.55);
    s.fill_circle(dot_cx * k, dot_cy * k, 4.0 * k, fg_col, 1.0);
    let w_sub = if fg_on {
        let fg_sub = format!("+{add_fps:.0} fps");
        s.text(rx * k, (title_y + 27.0) * k, 15.5 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Right, &fg_sub) / k
    } else {
        0.0
    };
    let fg_block_w = (w_title + 20.0).max(w_sub).max(96.0);
    let bar_x = (rx - fg_block_w - 11.0).max(lx + 210.0);
    let (bar_y, bar_h) = if fg_on { (y + 10.0, 44.0) } else { (y + 15.0, 32.0) };
    s.fill_rrect(bar_x * k, bar_y * k, 3.0 * k, bar_h * k, 1.5 * k, fg_col, 0.98);
    y += 74.0 + 4.0;

    // 3. Frametime Wave (clean directly beneath hero row — no redundant header text).
    let vram_over = f.card_memory.is_some_and(|[used, budget]| budget > 0 && used > budget);
    let peak_ms = f
        .slow
        .map(|s| s[2])
        .unwrap_or_else(|| f.last.iter().copied().fold(0.0f32, f32::max));
    let stress = vram_over || peak_ms >= 85.0 || f.slow.is_some_and(|s| s[0] >= 50.0);
    let wave_col = if stress { C_WINE } else { C_FG };

    s.draw_wave(lx * k, y * k, INSIDE * k, 40.0 * k, &f.last, wave_col, k);
    y += 40.0 + 11.0;

    // 4. Adaptive Trio Power & Thermal (3 columns, never shows `0°C` or `N/A`).
    struct TrioCell {
        icon: Icon,
        label: &'static str,
        badge: String,
        value: String,
        unit: &'static str,
        frac: f32,
        col: Rgb,
    }

    let gpu_util_pct = f.card.unwrap_or(0.0).clamp(0.0, 100.0);
    let col1 = if let Some(w) = f.gpu_watt {
        let (frac, badge, col) = if let Some(tgp) = f.gpu_tgp.filter(|&t| t > 1.0) {
            let p = (w / tgp).clamp(0.0, 1.0);
            let c = if p >= 0.94 { C_NATIVE } else if p >= 0.70 { C_WHITE } else { C_FG };
            (p, format!("{:.0}%", p * 100.0), c)
        } else {
            ((w / 150.0).clamp(0.05, 1.0), String::new(), C_WHITE)
        };
        TrioCell { icon: Icon::Bolt, label: "GPU W", badge, value: format!("{w:.1}"), unit: "W", frac, col }
    } else {
        let c = if gpu_util_pct >= 95.0 { C_WINE } else { C_FG };
        TrioCell {
            icon: Icon::Gauge,
            label: "GPU",
            badge: String::new(),
            value: f.card.map_or("--".into(), |u| format!("{u:.0}")),
            unit: "%",
            frac: gpu_util_pct / 100.0,
            col: c,
        }
    };

    let col2 = if let Some(deg) = f.gpu_temp {
        let c = temp_col(deg, 83.0, 72.0);
        let badge = f.card.map_or(String::new(), |u| format!("{u:.0}%"));
        TrioCell {
            icon: Icon::Therm,
            label: "GPU °C",
            badge,
            value: format!("{deg:.0}"),
            unit: "°C",
            frac: (deg / 100.0).clamp(0.0, 1.0),
            col: c,
        }
    } else if let Some([used, budget]) = f.card_memory {
        let part = (used as f32 / budget.max(1) as f32).clamp(0.0, 1.0);
        let c = if used > budget { C_BAD } else if part >= 0.88 { C_NATIVE } else { C_FG };
        TrioCell {
            icon: Icon::Vram,
            label: "VRAM",
            badge: format!("{:.0}%", part * 100.0),
            value: format!("{:.1}", gb(used)),
            unit: "GB",
            frac: part,
            col: c,
        }
    } else {
        TrioCell {
            icon: Icon::Therm,
            label: "GPU",
            badge: String::new(),
            value: "--".into(),
            unit: "",
            frac: 0.0,
            col: C_LABEL,
        }
    };

    let col3 = if let Some(deg) = f.cpu_temp {
        let c = temp_col(deg, 87.0, 76.0);
        let badge = f.processor.map_or(String::new(), |[g, _]| format!("{g:.0}%"));
        TrioCell {
            icon: Icon::Cpu,
            label: "CPU °C",
            badge,
            value: format!("{deg:.0}"),
            unit: "°C",
            frac: (deg / 100.0).clamp(0.0, 1.0),
            col: c,
        }
    } else if let Some([game, sys]) = f.processor {
        let c = if game >= 90.0 { C_BAD } else if game >= 75.0 { C_NATIVE } else { C_FG };
        TrioCell {
            icon: Icon::Cpu,
            label: "CPU",
            badge: format!("{sys:.0}%"),
            value: format!("{game:.0}"),
            unit: "%",
            frac: (sys / 100.0).clamp(0.0, 1.0),
            col: c,
        }
    } else {
        TrioCell {
            icon: Icon::Cpu,
            label: "CPU",
            badge: String::new(),
            value: "--".into(),
            unit: "",
            frac: 0.0,
            col: C_LABEL,
        }
    };

    let gap = 14.0;
    let cw = (INSIDE - 2.0 * gap) / 3.0;
    for (idx, cell) in [col1, col2, col3].iter().enumerate() {
        let cx = lx + idx as f32 * (cw + gap);
        s.draw_icon(cell.icon, cx * k, (y + 2.5) * k, 12.0 * k, cell.col);
        s.text((cx + 15.0) * k, y * k, 14.5 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, cell.label);
        if !cell.badge.is_empty() {
            s.text((cx + cw) * k, (y + 0.5) * k, 14.0 * k, 600, Face::Ui, 0.0, C_MUTED, 0.98, Align::Right, &cell.badge);
        }
        let vx = cx + s.text(cx * k, (y + 18.0) * k, 27.0 * k, 700, Face::Ui, 0.0, cell.col, 1.0, Align::Left, &cell.value) / k;
        if !cell.unit.is_empty() {
            s.text((vx + 3.5) * k, (y + 28.0) * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 0.98, Align::Left, cell.unit);
        }
        s.progress_bar(cx * k, (y + 50.0) * k, cw * k, 6.0 * k, cell.frac, cell.col, k, true);
    }
    y += 58.0;

    // 5. Hardware Bars (`GPU`, `VRAM`, `CPU`, `RAM`, optional `SHADERS`).
    if has_hw_section {
        y += 8.0;
        s.gradient_hairline(lx * k, y * k, INSIDE * k, (1.0 * k).max(1.0), false);
        y += 9.0;

        let bar_x = lx + 56.0;
        let bar_w = 182.0;

        if let Some(busy) = f.card {
            s.text(lx * k, y * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, "GPU");
            s.progress_bar(bar_x * k, (y + 6.5) * k, bar_w * k, 6.0 * k, busy / 100.0, C_WINE, k, false);
            if let Some(tgp) = f.gpu_tgp {
                let suf = format!(" /{tgp:.0}W");
                let sw = s.text(rx * k, (y + 0.5) * k, 14.5 * k, 600, Face::Ui, 0.0, C_MUTED, 0.98, Align::Right, &suf) / k;
                s.text((rx - sw) * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Right, &format!("{busy:.0}%"));
            } else {
                s.text(rx * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Right, &format!("{busy:.0}%"));
            }
            y += 24.0;
        }
        if let Some([used, budget]) = f.card_memory {
            let part = used as f32 / budget.max(1) as f32;
            let bar_col = if used > budget { C_BAD } else { C_FG };
            let txt_col = if used > budget { C_BAD } else { C_WHITE };
            s.text(lx * k, y * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, "VRAM");
            s.progress_bar(bar_x * k, (y + 6.5) * k, bar_w * k, 6.0 * k, part, bar_col, k, false);
            s.text(rx * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, txt_col, 1.0, Align::Right, &format!("{:.1} / {:.1} GB", gb(used), gb(budget)));
            y += 24.0;
        }
        if let Some([game, sys]) = f.processor {
            s.text(lx * k, y * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, "CPU");
            s.progress_bar(bar_x * k, (y + 6.5) * k, bar_w * k, 6.0 * k, sys / 100.0, C_WHITE, k, false);
            let suf = format!(" ({sys:.0}% sys)");
            let sw = s.text(rx * k, (y + 0.5) * k, 14.5 * k, 600, Face::Ui, 0.0, C_MUTED, 0.98, Align::Right, &suf) / k;
            s.text((rx - sw) * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, C_WHITE, 1.0, Align::Right, &format!("{game:.0}%"));
            y += 24.0;
        }
        if let Some([used, free]) = f.memory {
            let low_ram = free < (1 << 30);
            s.text(lx * k, y * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, "RAM");
            let suf = format!(" · {:.1} GB free", gb(free));
            let sw = s.text(rx * k, (y + 0.5) * k, 14.5 * k, 600, Face::Ui, 0.0, if low_ram { C_NATIVE } else { C_MUTED }, 0.98, Align::Right, &suf) / k;
            s.text((rx - sw) * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, if low_ram { C_NATIVE } else { C_WHITE }, 1.0, Align::Right, &format!("{:.1} GB", gb(used)));
            y += 22.0;
        }
        if has_shaders {
            s.text(lx * k, y * k, 15.0 * k, 700, Face::Ui, 0.0, C_LABEL, 1.0, Align::Left, "SHADERS");
            s.text(rx * k, y * k, 15.5 * k, 700, Face::Ui, 0.0, C_NATIVE, 1.0, Align::Right, &format!("{} building", f.waiting));
            y += 22.0;
        }
    }

    // 6. Percentiles Footer (3 columns: 1% LOW | 0.1% LOW | MAX).
    y += 8.0;
    s.gradient_hairline(lx * k, y * k, INSIDE * k, (1.0 * k).max(1.0), false);
    y += 9.0;

    let pct_col = if stress { C_WINE } else { C_FG };
    let mid_x = lx + INSIDE * 0.5;
    s.text(lx * k, y * k, 14.0 * k, 700, Face::Ui, 0.3 * k, C_MUTED, 1.0, Align::Left, "1% LOW");
    s.text(mid_x * k, y * k, 14.0 * k, 700, Face::Ui, 0.3 * k, C_MUTED, 1.0, Align::Center, "0.1% LOW");
    s.text(rx * k, y * k, 14.0 * k, 700, Face::Ui, 0.3 * k, C_MUTED, 1.0, Align::Right, "MAX");

    let vy = y + 18.0;
    if let Some([p1, p01, max_f]) = f.slow {
        let f1 = if p1 > 0.0 { 1000.0 / p1 } else { 0.0 };
        let f01 = if p01 > 0.0 { 1000.0 / p01 } else { 0.0 };
        let max_col = if max_f >= 80.0 { C_WINE } else { C_WHITE };
        // Left: 1% LOW
        let a = format!("{f1:.0}");
        let w_a = s.text(lx * k, vy * k, 18.0 * k, 700, Face::Ui, 0.0, pct_col, 1.0, Align::Left, &a) / k;
        s.text((lx + w_a + 5.0) * k, (vy + 2.5) * k, 14.5 * k, 600, Face::Ui, 0.0, C_MUTED, 0.98, Align::Left, &format!("{p1:.0}ms"));
        // Center: 0.1% LOW (measured exact width for true centering)
        let b1 = format!("{f01:.0}");
        let b2 = format!(" {p01:.0}ms");
        let w1_px = Surface::measure_text(18.0 * k, 700, Face::Ui, 0.0, &b1) / k;
        let w2_px = Surface::measure_text(14.5 * k, 600, Face::Ui, 0.0, &b2) / k;
        let cx0 = mid_x - (w1_px + w2_px) * 0.5;
        let w_b1 = s.text(cx0 * k, vy * k, 18.0 * k, 700, Face::Ui, 0.0, pct_col, 1.0, Align::Left, &b1) / k;
        s.text((cx0 + w_b1) * k, (vy + 2.5) * k, 14.5 * k, 600, Face::Ui, 0.0, C_MUTED, 0.98, Align::Left, &b2);
        // Right: MAX
        s.text(rx * k, vy * k, 18.0 * k, 700, Face::Ui, 0.0, max_col, 1.0, Align::Right, &format!("{max_f:.1} ms"));
    } else {
        s.text(lx * k, vy * k, 16.0 * k, 600, Face::Ui, 0.0, C_MUTED, 0.90, Align::Left, "--");
        s.text(mid_x * k, vy * k, 16.0 * k, 600, Face::Ui, 0.0, C_MUTED, 0.90, Align::Center, "--");
        s.text(rx * k, vy * k, 16.0 * k, 600, Face::Ui, 0.0, C_MUTED, 0.90, Align::Right, "--");
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_medium_hud_with_translucent_card_and_soft_shadow() {
        let wave: Vec<f32> = (0..120)
            .map(|i| 29.5 + ((i as f32 * 0.43).sin() * 2.4) + if i == 88 { 7.5 } else { 0.0 })
            .collect();
        let mut f = Figures::of_frames(&wave);
        f.shown = Some(2.0);
        f.fg_name = "XeSS";
        f.specs = ["i7-13620H".into(), "RTX 4050 (6 GB)".into(), "16 GB RAM".into()];
        f.card = Some(98.0);
        f.card_memory = Some([4_800 << 20, 5_000 << 20]);
        f.processor = Some([38.0, 46.0]);
        f.memory = Some([11_400 << 20, 4_600 << 20]);
        f.gpu_watt = Some(72.4);
        f.gpu_tgp = Some(100.0);
        f.gpu_temp = Some(69.0);
        f.gpu_clock_mhz = Some(2385);
        f.cpu_temp = Some(74.0);

        let ([w, h], bgra) = paint_medium(&f, [1920, 1080], 1.0);
        assert!(w >= 460 && w <= 500 && h >= 430 && h <= 520, "unexpected size {w}x{h}");
        assert_eq!(bgra.len(), (w * h) as usize);

        // Outer corners are completely transparent (zero hard clip box).
        assert_eq!(bgra[0] >> 24, 0);
        assert_eq!(bgra[w as usize - 1] >> 24, 0);

        // Center of the card has translucent dark alpha (~55%..75%, never opaque 255).
        let center_a = bgra[(h as usize / 2) * w as usize + (w as usize / 2)] >> 24;
        assert!((120..=230).contains(&center_a), "unexpected center alpha {center_a}");

        // Optional offline PPM visual proof dump when `AMER_HUD_PROOF_DIR` is set.
        if let Ok(dir) = std::env::var("AMER_HUD_PROOF_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            for (name, bg_fn) in [
                ("sky", (|x: usize, y: usize, w: usize, h: usize| -> [u8; 3] {
                    let fy = y as f32 / h.max(1) as f32;
                    let fx = x as f32 / w.max(1) as f32;
                    let sun = (1.0 - ((fx - 0.78).hypot(fy - 0.22) / 0.35)).clamp(0.0, 1.0).powi(2);
                    let r = (92.0 + 135.0 * fy + 140.0 * sun).min(255.0) as u8;
                    let g = (151.0 + 88.0 * fy + 100.0 * sun).min(255.0) as u8;
                    let b = (214.0 + 30.0 * fy + 40.0 * sun).min(255.0) as u8;
                    [r, g, b]
                }) as fn(usize, usize, usize, usize) -> [u8; 3]),
                ("glare", (|_, _, _, _| [248, 250, 252]) as fn(usize, usize, usize, usize) -> [u8; 3]),
                ("night", (|_, y, _, h| {
                    let fy = y as f32 / h.max(1) as f32;
                    [(12.0 + 12.0 * fy) as u8, (16.0 + 10.0 * fy) as u8, (34.0 + 14.0 * fy) as u8]
                }) as fn(usize, usize, usize, usize) -> [u8; 3]),
            ] {
                let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
                ppm.reserve((w * h * 3) as usize);
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        let [br, bg, bb] = bg_fn(x, y, w as usize, h as usize);
                        let t = bgra[y * w as usize + x];
                        let a = ((t >> 24) & 0xFF) as f32 / 255.0;
                        let pr = ((t >> 16) & 0xFF) as f32;
                        let pg = ((t >> 8) & 0xFF) as f32;
                        let pb = (t & 0xFF) as f32;
                        let r = (pr + f32::from(br) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                        let g = (pg + f32::from(bg) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                        let b = (pb + f32::from(bb) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                        ppm.extend_from_slice(&[r, g, b]);
                    }
                }
                let _ = std::fs::write(dir.join(format!("native-{name}.ppm")), ppm);
            }
        }
    }
}
