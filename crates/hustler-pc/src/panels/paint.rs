// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! A page as texels. Windows draws the words (GDI, in the letters of its own windows); the rest is done here.
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use super::page::{Colour, EDGE, GROUND, How, Mark, Page, Side};

/// Crisp AAA PC HUD corners, in the height of its text.
const ROUND: f32 = 0.35;

/// Texels with room for words of Windows'.
pub(super) struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    texels: *mut u32,
    size: [usize; 2],
    /// The letters used so far: their height, bold, heading face.
    fonts: Vec<(i32, bool, bool, HFONT)>,
}

impl Canvas {
    pub(super) fn new(size: [usize; 2]) -> Result<Canvas, String> {
        // SAFETY: plain creations; whatever one of them made goes with the canvas.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut canvas = Canvas { dc, bitmap: null_mut(), before: null_mut(), texels: null_mut(), size, fonts: Vec::new() };
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size[0] as i32,
                // (Upside down for Windows: the first row is the top one.)
                biHeight: -(size[1] as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let mut at = null_mut();
            canvas.bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut at, null_mut(), 0);
            if dc.is_null() || canvas.bitmap.is_null() || at.is_null() {
                return Err(format!("Windows has no room for a panel of {}x{}", size[0], size[1]));
            }
            canvas.texels = at.cast();
            canvas.before = SelectObject(dc, canvas.bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            Ok(canvas)
        }
    }

    /// What Windows calls it.
    pub(super) fn dc(&self) -> HDC {
        self.dc
    }

    /// Its texels, once Windows has drawn what it was asked for.
    pub(super) fn texels(&mut self) -> &mut [u32] {
        // SAFETY: the bitmap's own memory, four bytes a texel; nobody else has it.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.texels, self.size[0] * self.size[1])
        }
    }

    /// Fills what of a box lies on the canvas; from one corner to the other.
    fn fill(&mut self, from: [f32; 2], to: [f32; 2], colour: Colour) {
        let size = self.size;
        let span = |i: usize| {
            let n = size[i];
            let [a, b] = [from[i], to[i]].map(|v| v.round().clamp(0.0, n as f32) as usize);
            // (However thin it is, it is seen.)
            (a.min(n.saturating_sub(1)), if b > a { b } else { (a + 1).min(n) })
        };
        let ((left, right), (top, bottom)) = (span(0), span(1));
        for row in self.texels().chunks_exact_mut(size[0]).take(bottom).skip(top) {
            row[left..right].fill(texel(colour));
        }
    }

    fn font(&mut self, height: i32, bold: bool, heading: bool) -> HFONT {
        if let Some(&(.., font)) = self.fonts.iter().find(|f| (f.0, f.1, f.2) == (height, bold, heading)) {
            return font;
        }
        let face = if heading { "Bahnschrift SemiBold Condensed\0" } else { "Segoe UI\0" };
        let name: Vec<u16> = face.encode_utf16().collect();
        let weight = if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32;
        // SAFETY: a plain creation; the name ends with a nought.
        let font = unsafe {
            let (set, precision, clip) = (DEFAULT_CHARSET as u32, OUT_TT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32);
            CreateFontW(-height, 0, 0, 0, weight, 0, 0, 0, set, precision, clip, ANTIALIASED_QUALITY as u32, u32::from(DEFAULT_PITCH), name.as_ptr())
        };
        self.fonts.push((height, bold, heading, font));
        font
    }

    fn words(&mut self, from: [f32; 2], to: [f32; 2], text: &str, height: f32, how: &How) {
        let font = self.font((height.round() as i32).max(1), how.bold, how.heading);
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut room = RECT { left: from[0].round() as i32, top: from[1].round() as i32, right: to[0].round() as i32, bottom: to[1].round() as i32 };
        let side = match how.side {
            Side::Left => DT_LEFT,
            Side::Middle => DT_CENTER,
            Side::Right => DT_RIGHT,
        };
        let lines = if how.wrap { DT_WORDBREAK | DT_EDITCONTROL } else { DT_SINGLELINE | DT_VCENTER };
        let [r, g, b] = how.colour.map(u32::from);
        // SAFETY: the canvas's own; the text is as long as is said.
        unsafe {
            let before = SelectObject(self.dc, font);
            SetTextColor(self.dc, r | g << 8 | b << 16);
            DrawTextW(self.dc, wide.as_ptr(), wide.len() as i32, &mut room, side | lines | DT_NOPREFIX | DT_END_ELLIPSIS);
            SelectObject(self.dc, before);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: what it made, once; nothing of it is chosen any more when it goes.
        unsafe {
            if !self.before.is_null() {
                SelectObject(self.dc, self.before);
            }
            self.fonts.iter().for_each(|&(.., font)| _ = DeleteObject(font));
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

fn texel([r, g, b]: Colour) -> u32 {
    u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b)
}

/// The page with text `em` texels high: its size, and its texels as [`super::Pane`] has them.
pub(super) fn paint(page: &Page, em: f32) -> Result<([u32; 2], Vec<u32>), String> {
    if page.vignette {
        return paint_vignette(page, em);
    }
    let size = page.size.map(|n| (n * em).ceil().clamp(1.0, 8192.0) as usize);
    let mut canvas = Canvas::new(size)?;
    canvas.texels().fill(texel(GROUND));
    let px = |at: [f32; 2]| at.map(|n| n * em);
    let far = |at: [f32; 2], size: [f32; 2]| [(at[0] + size[0]) * em, (at[1] + size[1]) * em];
    for mark in &page.marks {
        match *mark {
            Mark::Box { at, size, colour } => canvas.fill(px(at), far(at, size), colour),
            Mark::Columns { at, size, ref numbers, top, ref lines, colour } => {
                let ([left, up], [right, down]) = (px(at), far(at, size));
                let height = |n: f32| (n / top).clamp(0.0, 1.0) * (down - up);
                let each = (right - left) / numbers.len().max(1) as f32;
                for (i, &n) in numbers.iter().enumerate() {
                    let x = left + each * i as f32;
                    canvas.fill([x, down - height(n)], [x + each, down], colour(n));
                }
                for &n in lines {
                    let y = down - height(n);
                    canvas.fill([left, y], [right, y], super::page::EDGE);
                }
            }
            Mark::Words { .. } => {}
        }
    }
    for mark in &page.marks {
        if let Mark::Words { at, size, text, how } = mark {
            canvas.words(px(*at), far(*at, *size), text, em * how.em, how);
        }
    }
    let [width, height] = size;
    let round = (ROUND * em).min(width.min(height) as f32 / 2.0);
    let mut texels = canvas.texels().to_vec();
    for (i, t) in texels.iter_mut().enumerate() {
        *t = laid(*t, inside([i % width, i / width], size, round), page.covers);
    }
    Ok((size.map(|n| n as u32), texels))
}

/// AMER S6 Edge-Fade Vignette renderer (F9 Small): zero hard box or border, crisp GDI text with
/// dark readability halo over a soft elliptical vignette fading cleanly to 0 at all edges.
fn paint_vignette(page: &Page, em: f32) -> Result<([u32; 2], Vec<u32>), String> {
    let size = page.size.map(|n| (n * em).ceil().clamp(1.0, 8192.0) as usize);
    let [width, height] = size;
    let mut canvas = Canvas::new(size)?;
    // Premultiplied [r, g, b, a] in 0..=1.
    let mut out = vec![[0.0f32; 4]; width * height];
    let put = |buf: &mut [[f32; 4]], x: i32, y: i32, [r, g, b]: Colour, alpha: f32| {
        if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 || alpha <= 0.0 {
            return;
        }
        let a = alpha.min(1.0);
        let keep = 1.0 - a;
        let p = &mut buf[y as usize * width + x as usize];
        p[0] = (f32::from(r) / 255.0) * a + p[0] * keep;
        p[1] = (f32::from(g) / 255.0) * a + p[1] * keep;
        p[2] = (f32::from(b) / 255.0) * a + p[2] * keep;
        p[3] = a + p[3] * keep;
    };
    let px = |at: [f32; 2]| at.map(|n| n * em);
    let far = |at: [f32; 2], sz: [f32; 2]| [(at[0] + sz[0]) * em, (at[1] + sz[1]) * em];

    // 1. Accent bars / boxes (e.g., thin Capcom Wine bar on Row 2).
    for mark in &page.marks {
        if let Mark::Box { at, size: sz, colour } = *mark {
            let ([x0, y0], [x1, y1]) = (px(at), far(at, sz));
            let ix0 = x0.round().clamp(0.0, width as f32) as i32;
            let iy0 = y0.round().clamp(0.0, height as f32) as i32;
            let ix1 = x1.round().clamp(0.0, width as f32).max((ix0 + 2) as f32) as i32;
            let iy1 = y1.round().clamp(0.0, height as f32).max((iy0 + 1) as f32) as i32;
            for yy in iy0..iy1 {
                for xx in ix0..ix1 {
                    put(&mut out, xx, yy, colour, 240.0 / 255.0);
                }
            }
        }
    }

    // 2. Words rendered into white-on-black mask, composited with dark readability halo + color.
    for mark in &page.marks {
        let Mark::Words { at, size: sz, text, how } = mark else { continue };
        let ([x0, y0], [x1, y1]) = (px(*at), far(*at, *sz));
        canvas.texels().fill(0);
        let white_how = How { colour: [255, 255, 255], ..*how };
        let text_h = em * how.em;
        canvas.words([x0, y0], [x1, y1], text, text_h, &white_how);
        let mask_px = canvas.texels();
        let rx0 = (x0.floor() as i32).clamp(0, width as i32) as usize;
        let ry0 = (y0.floor() as i32).clamp(0, height as i32) as usize;
        let rx1 = (x1.ceil() as i32).clamp(0, width as i32) as usize;
        let ry1 = (y1.ceil() as i32).clamp(0, height as i32) as usize;
        let off = (text_h / 14.0).round().max(1.0) as i32;
        for (dx, dy, col, alpha) in [
            (off, off, [0u8, 0, 0], 0.80f32),
            (off, 0, [0u8, 0, 0], 0.55),
            (0, off, [0u8, 0, 0], 0.55),
            (-off, 0, [0u8, 0, 0], 0.30),
            (0, -off, [0u8, 0, 0], 0.30),
            (0, 0, how.colour, 1.0),
        ] {
            for yy in ry0..ry1 {
                let row = &mask_px[yy * width..yy * width + width];
                for xx in rx0..rx1 {
                    let t = row[xx];
                    let cov = ((t >> 16) & 0xFF).max((t >> 8) & 0xFF).max(t & 0xFF);
                    if cov > 0 {
                        put(&mut out, xx as i32 + dx, yy as i32 + dy, col, alpha * (cov as f32 / 255.0));
                    }
                }
            }
        }
    }

    // 3. Elliptical S6 Edge-Fade Vignette composited UNDER text & accent bar (matched 1:1 with Classic).
    const BG: [[f32; 3]; 4] = [
        [11.0 / 255.0, 12.0 / 255.0, 15.0 / 255.0],
        [19.0 / 255.0, 21.0 / 255.0, 26.0 / 255.0],
        [11.0 / 255.0, 12.0 / 255.0, 15.0 / 255.0],
        [15.0 / 255.0, 17.0 / 255.0, 21.0 / 255.0],
    ];
    let base_op = (0.78f32 * 0.92).clamp(0.0, 0.88);
    let (w_f, h_f) = (width.max(2) as f32, height.max(2) as f32);
    let (cx, cy) = (w_f * 0.5, h_f * 0.5);
    let mut texels = vec![0u32; width * height];
    for y in 0..height {
        let dy = (y as f32 + 0.5 - cy) / (h_f * 0.5);
        let fy = y as f32 / (h_f - 1.0);
        for x in 0..width {
            let idx = y * width + x;
            let mut p = out[idx];
            let dx = (x as f32 + 0.5 - cx) / (w_f * 0.5);
            let dist = (dx * dx + dy * dy).sqrt();
            let falloff = (1.0 - dist).clamp(0.0, 1.0).powf(1.65);
            let s_op = base_op * falloff;
            if s_op > 0.0 {
                let fx = x as f32 / (w_f - 1.0);
                let under = s_op * (1.0 - p[3]);
                for i in 0..3 {
                    let top = BG[0][i] + (BG[1][i] - BG[0][i]) * fx;
                    let bottom = BG[2][i] + (BG[3][i] - BG[2][i]) * fx;
                    p[i] = (p[i] + under * (top + (bottom - top) * fy)).min(1.0);
                }
                p[3] = (p[3] + under).min(1.0);
            }
            let a = (p[3] * 255.0).round().clamp(0.0, 255.0) as u32;
            let r = (p[0] * 255.0).round().clamp(0.0, 255.0) as u32;
            let g = (p[1] * 255.0).round().clamp(0.0, 255.0) as u32;
            let b = (p[2] * 255.0).round().clamp(0.0, 255.0) as u32;
            texels[idx] = (a << 24) | (r << 16) | (g << 8) | b;
        }
    }
    Ok((size.map(|n| n as u32), texels))
}

/// How far inside the panel's edge the middle of a texel lies (below nought: outside), where its corners are as round as this.
fn inside(at: [usize; 2], size: [usize; 2], round: f32) -> f32 {
    let [x, y] = [0, 1].map(|i| {
        let middle = at[i] as f32 + 0.5;
        middle.min(size[i] as f32 - middle)
    });
    if x < round && y < round { round - (round - x).hypot(round - y) } else { x.min(y) }
}

/// A texel of the panel as it lies over the picture: a thin line along the edge, nothing outside.
fn laid(t: u32, inside: f32, covers: f32) -> u32 {
    let there = (inside + 0.5).clamp(0.0, 1.0);
    let line = (1.5 - inside).clamp(0.0, 1.0);
    let covers = covers * there;
    let part = |shift: u32, edge: u8| {
        let c = (t >> shift & 255) as f32;
        ((c + (f32::from(edge) - c) * line) * covers).round() as u32
    };
    let [r, g, b] = EDGE;
    ((covers * 255.0).round() as u32) << 24 | part(16, r) << 16 | part(8, g) << 8 | part(0, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panels::page::{ACCENT, GOOD, TEXT, WARN};

    #[test]
    fn a_page_becomes_texels_that_lie_over_a_picture() {
        let mut page = Page::wide(20.0);
        page.more(10.0);
        page.fill([1.0, 1.0], [4.0, 2.0], ACCENT);
        page.words([6.0, 1.0], [12.0, 2.0], "Settings", How::of(TEXT).em(1.5).bold());
        page.words([6.0, 5.0], [12.0, 1.0], "in the middle", How::of(TEXT).at(Side::Middle));
        let numbers = vec![1.0, 2.0, 4.0, 40.0];
        page.marks.push(Mark::Columns { at: [1.0, 5.0], size: [4.0, 4.0], numbers, top: 4.0, lines: vec![3.0], colour: |n| if n > 3.0 { WARN } else { GOOD } });
        let ([w, h], texels) = paint(&page, 10.0).unwrap();
        assert_eq!(([w, h], texels.len()), ([200, 100], 20_000));
        let at = |x: usize, y: usize| texels[y * 200 + x];
        let over = |c: Colour| laid(texel(c), 50.0, page.covers);
        assert_eq!(over([255, 255, 255]), 0xf0f0_f0f0, "the colours are multiplied by how much it covers");
        assert_eq!((at(100, 2), at(30, 20), at(9, 20), at(50, 20)), (over(GROUND), over(ACCENT), over(GROUND), over(GROUND)));
        // Columns: a quarter, a half, all, and no higher than all; the line lies over them.
        let column = |x: usize| (50..90).filter(|&y| at(x, y) != over(GROUND) && at(x, y) != over(EDGE)).count();
        assert_eq!([15, 25, 35, 45].map(column), [10, 20, 39, 39]);
        assert_eq!([at(15, 60), at(35, 60)], [over(EDGE); 2]);
        assert_eq!((at(15, 85), at(35, 85), at(45, 55)), (over(GOOD), over(WARN), over(WARN)));
        // The corner is round, with nothing outside and a line along the edge.
        assert_eq!((at(0, 0), at(199, 99)), (0, 0));
        assert_eq!(at(100, 0) >> 24, 240);
        assert_ne!(at(100, 0), at(100, 2));
        // Words are drawn where they are to be, and nowhere else.
        let drawn = |xs: std::ops::Range<usize>, ys: std::ops::Range<usize>| ys.flat_map(|y| xs.clone().map(move |x| (x, y))).filter(|&(x, y)| at(x, y) != over(GROUND)).count();
        assert!(drawn(60..180, 10..30) > 100);
        assert_eq!(drawn(60..180, 32..48), 0);
        let (left, right) = (drawn(60..80, 50..60), drawn(160..180, 50..60));
        assert!(drawn(80..160, 50..60) > 50 && left == 0 && right == 0, "{left} {right}");
    }

    #[test]
    fn a_long_text_goes_on_in_the_next_line_or_is_cut_off() {
        let text = "a text that is far longer than the room there is for it on this panel";
        let rows = |how: How| {
            let mut page = Page::wide(12.0);
            page.more(8.0);
            page.words([1.0, 1.0], [10.0, 6.0], text, how);
            let ([w, _], texels) = paint(&page, 20.0).unwrap();
            let ground = laid(texel(GROUND), 50.0, page.covers);
            let ink: Vec<_> = texels.chunks(w as usize).map(|row| row[10..row.len() - 10].iter().any(|&t| t != ground)).collect();
            // (The edge above and below is a row of its own.)
            let from = 4;
            ink[from..ink.len() - 4].windows(2).filter(|w| !w[0] && w[1]).count()
        };
        assert_eq!(rows(How::of(TEXT)), 1);
        assert!(rows(How::of(TEXT).wrap()) >= 3);
    }

    #[test]
    fn vignette_fades_to_zero_at_edges_with_crisp_text() {
        let mut f = crate::panels::figures::Figures::of_frames(&[22.2; 100]);
        f.shown = Some(2.0);
        let page = f.page(false);
        assert!(page.vignette);
        let ([w, h], texels) = paint(&page, 17.0).unwrap();
        let (wu, hu) = (w as usize, h as usize);
        // Zero hard box/border: all four corners are fully transparent.
        assert_eq!(texels[0] >> 24, 0);
        assert_eq!(texels[wu - 1] >> 24, 0);
        assert_eq!(texels[(hu - 1) * wu] >> 24, 0);
        assert_eq!(texels[hu * wu - 1] >> 24, 0);
        // Center has soft vignette shadow + bright colored text pixels.
        assert!((texels[(hu / 2) * wu + (wu / 2)] >> 24) >= 120);
        let bright = texels.iter().filter(|&&t| ((t >> 16) & 0xFF) > 120 || ((t >> 8) & 0xFF) > 180).count();
        assert!(bright > 150, "expected crisp S6 text pixels, got {bright}");
    }
}
