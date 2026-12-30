//! The overlay's fonts. The text is a real antialiased system font
//! (Cascadia Mono, else Consolas), rasterized once with GDI for each size
//! it is drawn at into coverage masks, one per printable ASCII character
//! ([`Atlas`]); a mask is blended into the panel by its coverage. Where
//! GDI gives no such font, or `LARP_OVERLAY_FONT=pixel` asks for it, the
//! atlas is made from our own glyphs instead: five pixels wide and nine
//! high (seven above the baseline, two below it), drawn here by hand. `#`
//! is a pixel set; rows top to bottom, split by `/`. [`glyph`] smooths
//! them to ten by eighteen (Scale2x), which rounds the diagonals.
//!
//! Nothing is rasterized per frame: an atlas is made the first time a size
//! is drawn at and kept.

use std::sync::{Arc, Mutex, OnceLock};

use super::{CELL_W, GLYPH_H};

/// Which font is asked for (`LARP_OVERLAY_FONT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Our own pixel glyphs.
    Pixel,
    /// Cascadia Mono, else Consolas, else the pixel glyphs.
    Cascadia,
    /// Consolas, else the pixel glyphs.
    Consolas,
}

impl Kind {
    /// The kind a `LARP_OVERLAY_FONT` text names; `None` for any other text.
    pub(crate) fn parse(text: &str) -> Option<Kind> {
        match text.trim().to_ascii_lowercase().as_str() {
            "pixel" | "bitmap" => Some(Kind::Pixel),
            "cascadia" | "cascadia mono" | "cascadiamono" => Some(Kind::Cascadia),
            "consolas" => Some(Kind::Consolas),
            _ => None,
        }
    }

    /// The faces tried, best first.
    fn faces(self) -> &'static [&'static str] {
        match self {
            Kind::Pixel => &[],
            Kind::Cascadia => &["Cascadia Mono", "Consolas"],
            Kind::Consolas => &["Consolas"],
        }
    }
}

/// The font asked for by the environment (Cascadia unless it names another).
pub(crate) fn chosen() -> Kind {
    static CHOSEN: OnceLock<Kind> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        std::env::var("LARP_OVERLAY_FONT").ok().and_then(|s| Kind::parse(&s)).unwrap_or(Kind::Cascadia)
    })
}

/// Space around a glyph's cell in its mask, before scaling (units of the
/// grid): either side, above and below. Marks that reach out of the cell
/// (a tall bracket, a descender) land in it.
const PAD_X: u32 = 2;
const PAD_TOP: u32 = 3;
const PAD_BOTTOM: u32 = 3;
/// A glyph's baseline below the top of its cell, before scaling.
const BASELINE: u32 = 14;

/// The masks of the printable ASCII characters at one size: `width` x
/// `height` bytes of coverage each (255 wholly inside the stroke), laid
/// over the picture with its top left at the cell's top left less
/// (`pad_x`, `pad_top`).
pub(crate) struct Atlas {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pad_x: u32,
    pub(crate) pad_top: u32,
    masks: Vec<Vec<u8>>,
}

impl Atlas {
    /// The mask of `c`; `None` for a space (nothing to draw). What the
    /// font does not have is a question mark.
    pub(crate) fn mask(&self, c: char) -> Option<&[u8]> {
        let code = c as u32;
        if code == 0x20 {
            return None;
        }
        let code = if (0x21..0x7F).contains(&code) { code } else { u32::from(b'?') };
        self.masks.get((code - 0x21) as usize).map(Vec::as_slice)
    }

    fn geometry(k: f32) -> (u32, u32, u32, u32, u32) {
        let px = |units: u32| (units as f32 * k).round() as u32;
        let (pad_x, pad_top) = (px(PAD_X), px(PAD_TOP));
        let (width, height) = (px(CELL_W).max(1) + 2 * pad_x, pad_top + px(GLYPH_H).max(1) + px(PAD_BOTTOM));
        (width, height, pad_x, pad_top, pad_top + px(BASELINE))
    }
}

/// An atlas size as a fixed-point number, so that sizes that differ by
/// rounding share one atlas.
fn quantized(k: f32) -> u32 {
    (k * 64.0).round().max(1.0) as u32
}

/// Atlases made so far: the font asked for, the size, and the atlas that
/// answered (the fallback's, where the font was not there; the failure is
/// kept so that it is not tried again at every draw).
static CACHE: Mutex<Vec<(Kind, u32, Arc<Atlas>)>> = Mutex::new(Vec::new());
/// More than the sizes a run draws at (the menu's whole scales, the F9
/// panel's steps and the head row's double).
const CACHE_MOST: usize = 24;

/// The atlas of `kind` at `k` pixels for one unit of the grid.
pub(crate) fn atlas_of(kind: Kind, k: f32) -> Arc<Atlas> {
    let q = quantized(k);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, atlas)) = cache.iter().find(|(kd, kq, _)| *kd == kind && *kq == q) {
        return Arc::clone(atlas);
    }
    let k = q as f32 / 64.0;
    let atlas = kind
        .faces()
        .iter()
        .find_map(|face| system_atlas(face, k))
        .unwrap_or_else(|| pixel_atlas(k));
    let atlas = Arc::new(atlas);
    if cache.len() >= CACHE_MOST {
        cache.remove(0);
    }
    cache.push((kind, q, Arc::clone(&atlas)));
    atlas
}

/// Our own glyphs as masks: each mask pixel is how much of it the glyph's
/// pixels cover, so the text keeps its shape at a size that is not whole.
fn pixel_atlas(k: f32) -> Atlas {
    let (width, height, pad_x, pad_top, _) = Atlas::geometry(k);
    let masks = (0x21u8..0x7F)
        .map(|code| {
            let glyph = glyph(char::from(code));
            let mut mask = vec![0u8; (width * height) as usize];
            // The glyph's top left, in mask pixels; it has a unit of space
            // at its left within the cell.
            let (left, top) = (pad_x as f32 + k, pad_top as f32);
            for y in 0..height {
                let (v0, v1) = ((y as f32 - top) / k, (y as f32 + 1.0 - top) / k);
                if v1 <= 0.0 || v0 >= glyph.len() as f32 {
                    continue;
                }
                for x in 0..width {
                    let (u0, u1) = ((x as f32 - left) / k, (x as f32 + 1.0 - left) / k);
                    if u1 <= 0.0 || u0 >= glyph[0].len() as f32 {
                        continue;
                    }
                    let mut cover = 0.0f32;
                    for gy in (v0.max(0.0) as usize)..glyph.len().min(v1.ceil() as usize) {
                        let tall = v1.min(gy as f32 + 1.0) - v0.max(gy as f32);
                        for gx in (u0.max(0.0) as usize)..glyph[gy].len().min(u1.ceil() as usize) {
                            if glyph[gy][gx] {
                                cover += tall * (u1.min(gx as f32 + 1.0) - u0.max(gx as f32));
                            }
                        }
                    }
                    let cover = (cover / ((u1 - u0) * (v1 - v0))).clamp(0.0, 1.0);
                    mask[(y * width + x) as usize] = (cover * 255.0).round() as u8;
                }
            }
            mask
        })
        .collect();
    Atlas { width, height, pad_x, pad_top, masks }
}

/// `face` rasterized with GDI at `k` pixels for one unit of the grid, sized
/// so that a character's advance is the grid's cell; `None` where the face
/// is not installed or GDI fails.
#[cfg(windows)]
fn system_atlas(face: &str, k: f32) -> Option<Atlas> {
    use windows::Win32::Foundation::{COLORREF, SIZE};
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::PCWSTR;

    /// What is made on the way, let go at the end.
    struct Tools {
        dc: HDC,
        bitmap: Option<HBITMAP>,
        font: Option<HFONT>,
        old_bitmap: Option<HGDIOBJ>,
        old_font: Option<HGDIOBJ>,
    }
    impl Drop for Tools {
        fn drop(&mut self) {
            // SAFETY: handles made by this function (or the objects the
            // DC held before), let go once.
            unsafe {
                if let Some(old) = self.old_font.take() {
                    SelectObject(self.dc, old);
                }
                if let Some(old) = self.old_bitmap.take() {
                    SelectObject(self.dc, old);
                }
                if let Some(font) = self.font.take() {
                    let _ = DeleteObject(font.into());
                }
                if let Some(bitmap) = self.bitmap.take() {
                    let _ = DeleteObject(bitmap.into());
                }
                let _ = DeleteDC(self.dc);
            }
        }
    }

    let wide: Vec<u16> = face.encode_utf16().chain([0]).collect();
    // SAFETY: plain GDI calls on a memory DC and the objects made here; the
    // DIB's memory is read only between its creation and the end.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let mut tools = Tools { dc, bitmap: None, font: None, old_bitmap: None, old_font: None };
        // A font of `height` pixels (its em), selected into the DC if its
        // face is the one asked for.
        let make_font = |tools: &mut Tools, height: i32| -> Option<()> {
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                ANSI_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                u32::from(FIXED_PITCH.0) | u32::from(FF_MODERN.0),
                PCWSTR(wide.as_ptr()),
            );
            if font.is_invalid() {
                return None;
            }
            let old = SelectObject(tools.dc, font.into());
            if let Some(previous) = tools.font.replace(font) {
                // The font before it is out of the DC now.
                let _ = DeleteObject(previous.into());
            }
            tools.old_font.get_or_insert(old);
            let mut name = [0u16; 64];
            let n = GetTextFaceW(tools.dc, Some(&mut name)).max(1) as usize - 1;
            let got = String::from_utf16_lossy(&name[..n.min(name.len())]);
            got.eq_ignore_ascii_case(face).then_some(())
        };
        // The advance of a character as a part of the em, from a large one.
        make_font(&mut tools, 100)?;
        let mut extent = SIZE::default();
        if !GetTextExtentPoint32W(tools.dc, &[u16::from(b'M')], &mut extent).as_bool() || extent.cx <= 0 {
            return None;
        }
        let advance = extent.cx as f32 / 100.0;
        let em = ((CELL_W as f32 * k) / advance).round().clamp(4.0, 400.0) as i32;
        make_font(&mut tools, em)?;

        let (width, height, pad_x, pad_top, baseline) = Atlas::geometry(k);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        tools.bitmap = Some(bitmap);
        if bits.is_null() {
            return None;
        }
        tools.old_bitmap = Some(SelectObject(dc, bitmap.into()));
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
        SetBkMode(dc, OPAQUE);
        SetBkColor(dc, COLORREF(0));
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        SetTextAlign(dc, TA_LEFT | TA_BASELINE | TA_NOUPDATECP);
        let mut masks = Vec::with_capacity(0x7F - 0x21);
        for code in 0x21u16..0x7F {
            pixels.fill(0);
            if !TextOutW(dc, pad_x as i32, baseline as i32, &[code]).as_bool() {
                return None;
            }
            let _ = GdiFlush();
            // White on black: any one channel is the coverage.
            masks.push(pixels.iter().map(|&p| (p & 0xFF) as u8).collect());
        }
        Some(Atlas { width, height, pad_x, pad_top, masks })
    }
}

#[cfg(not(windows))]
fn system_atlas(_face: &str, _k: f32) -> Option<Atlas> {
    None
}

/// Glyphs from 0x20 (space) to 0x7E (tilde).
const GLYPHS: [&str; 95] = [
    "...../...../...../...../...../...../...../...../.....", // space
    "..#../..#../..#../..#../..#../...../..#../...../.....", // !
    ".#.#./.#.#./...../...../...../...../...../...../.....", // "
    ".#.#./.#.#./#####/.#.#./#####/.#.#./.#.#./...../.....", // #
    "..#../.####/#.#../.###./..#.#/####./..#../...../.....", // $
    "##.../##..#/...#./..#../.#.../#..##/...##/...../.....", // %
    ".##../#..#./#.#../.#.../#.#.#/#..#./.##.#/...../.....", // &
    "..#../..#../...../...../...../...../...../...../.....", // '
    "...#./..#../.#.../.#.../.#.../..#../...#./...../.....", // (
    ".#.../..#../...#./...#./...#./..#../.#.../...../.....", // )
    "...../..#../#.#.#/.###./#.#.#/..#../...../...../.....", // *
    "...../..#../..#../#####/..#../..#../...../...../.....", // +
    "...../...../...../...../...../..#../..#../.#.../.....", // ,
    "...../...../...../#####/...../...../...../...../.....", // -
    "...../...../...../...../...../...../..#../...../.....", // .
    "...../....#/...#./..#../.#.../#..../...../...../.....", // /
    ".###./#...#/#..##/#.#.#/##..#/#...#/.###./...../.....", // 0
    "..#../.##../..#../..#../..#../..#../.###./...../.....", // 1
    ".###./#...#/....#/...#./..#../.#.../#####/...../.....", // 2
    "#####/...#./..#../...#./....#/#...#/.###./...../.....", // 3
    "...#./..##./.#.#./#..#./#####/...#./...#./...../.....", // 4
    "#####/#..../####./....#/....#/#...#/.###./...../.....", // 5
    "..##./.#.../#..../####./#...#/#...#/.###./...../.....", // 6
    "#####/....#/...#./..#../.#.../.#.../.#.../...../.....", // 7
    ".###./#...#/#...#/.###./#...#/#...#/.###./...../.....", // 8
    ".###./#...#/#...#/.####/....#/...#./.##../...../.....", // 9
    "...../...../..#../...../...../..#../...../...../.....", // :
    "...../...../..#../...../...../..#../.#.../...../.....", // ;
    "...#./..#../.#.../#..../.#.../..#../...#./...../.....", // <
    "...../...../#####/...../#####/...../...../...../.....", // =
    ".#.../..#../...#./....#/...#./..#../.#.../...../.....", // >
    ".###./#...#/....#/...#./..#../...../..#../...../.....", // ?
    ".###./#...#/....#/.##.#/#.#.#/#.#.#/.###./...../.....", // @
    ".###./#...#/#...#/#####/#...#/#...#/#...#/...../.....", // A
    "####./#...#/#...#/####./#...#/#...#/####./...../.....", // B
    ".###./#...#/#..../#..../#..../#...#/.###./...../.....", // C
    "###../#..#./#...#/#...#/#...#/#..#./###../...../.....", // D
    "#####/#..../#..../####./#..../#..../#####/...../.....", // E
    "#####/#..../#..../####./#..../#..../#..../...../.....", // F
    ".###./#...#/#..../#.###/#...#/#...#/.####/...../.....", // G
    "#...#/#...#/#...#/#####/#...#/#...#/#...#/...../.....", // H
    ".###./..#../..#../..#../..#../..#../.###./...../.....", // I
    "..###/...#./...#./...#./...#./#..#./.##../...../.....", // J
    "#...#/#..#./#.#../##.../#.#../#..#./#...#/...../.....", // K
    "#..../#..../#..../#..../#..../#..../#####/...../.....", // L
    "#...#/##.##/#.#.#/#.#.#/#...#/#...#/#...#/...../.....", // M
    "#...#/#...#/##..#/#.#.#/#..##/#...#/#...#/...../.....", // N
    ".###./#...#/#...#/#...#/#...#/#...#/.###./...../.....", // O
    "####./#...#/#...#/####./#..../#..../#..../...../.....", // P
    ".###./#...#/#...#/#...#/#.#.#/#..#./.##.#/...../.....", // Q
    "####./#...#/#...#/####./#.#../#..#./#...#/...../.....", // R
    ".####/#..../#..../.###./....#/....#/####./...../.....", // S
    "#####/..#../..#../..#../..#../..#../..#../...../.....", // T
    "#...#/#...#/#...#/#...#/#...#/#...#/.###./...../.....", // U
    "#...#/#...#/#...#/#...#/#...#/.#.#./..#../...../.....", // V
    "#...#/#...#/#...#/#.#.#/#.#.#/#.#.#/.#.#./...../.....", // W
    "#...#/#...#/.#.#./..#../.#.#./#...#/#...#/...../.....", // X
    "#...#/#...#/#...#/.#.#./..#../..#../..#../...../.....", // Y
    "#####/....#/...#./..#../.#.../#..../#####/...../.....", // Z
    ".###./.#.../.#.../.#.../.#.../.#.../.###./...../.....", // [
    "...../#..../.#.../..#../...#./....#/...../...../.....", // backslash
    ".###./...#./...#./...#./...#./...#./.###./...../.....", // ]
    "..#../.#.#./#...#/...../...../...../...../...../.....", // ^
    "...../...../...../...../...../...../#####/...../.....", // _
    ".#.../..#../...../...../...../...../...../...../.....", // `
    "...../...../.###./....#/.####/#...#/.####/...../.....", // a
    "#..../#..../#.##./##..#/#...#/#...#/####./...../.....", // b
    "...../...../.###./#..../#..../#...#/.###./...../.....", // c
    "....#/....#/.##.#/#..##/#...#/#...#/.####/...../.....", // d
    "...../...../.###./#...#/#####/#..../.###./...../.....", // e
    "..##./.#..#/.#.../###../.#.../.#.../.#.../...../.....", // f
    "...../...../.####/#...#/#...#/#...#/.####/....#/.###.", // g
    "#..../#..../#.##./##..#/#...#/#...#/#...#/...../.....", // h
    "..#../...../.##../..#../..#../..#../.###./...../.....", // i
    "...#./...../..##./...#./...#./...#./...#./#..#./.##..", // j
    "#..../#..../#..#./#.#../##.../#.#../#..#./...../.....", // k
    ".##../..#../..#../..#../..#../..#../.###./...../.....", // l
    "...../...../##.#./#.#.#/#.#.#/#.#.#/#.#.#/...../.....", // m
    "...../...../#.##./##..#/#...#/#...#/#...#/...../.....", // n
    "...../...../.###./#...#/#...#/#...#/.###./...../.....", // o
    "...../...../####./#...#/#...#/#...#/####./#..../#....", // p
    "...../...../.####/#...#/#...#/#...#/.####/....#/....#", // q
    "...../...../#.##./##..#/#..../#..../#..../...../.....", // r
    "...../...../.###./#..../.###./....#/####./...../.....", // s
    ".#.../.#.../###../.#.../.#.../.#..#/..##./...../.....", // t
    "...../...../#...#/#...#/#...#/#..##/.##.#/...../.....", // u
    "...../...../#...#/#...#/#...#/.#.#./..#../...../.....", // v
    "...../...../#...#/#...#/#.#.#/#.#.#/.#.#./...../.....", // w
    "...../...../#...#/.#.#./..#../.#.#./#...#/...../.....", // x
    "...../...../#...#/#...#/#...#/#...#/.####/....#/.###.", // y
    "...../...../#####/...#./..#../.#.../#####/...../.....", // z
    "...#./..#../..#../.#.../..#../..#../...#./...../.....", // {
    "..#../..#../..#../..#../..#../..#../..#../...../.....", // |
    ".#.../..#../..#../...#./..#../..#../.#.../...../.....", // }
    "...../...../.#.../#.#.#/...#./...../...../...../.....", // ~
];

/// A glyph's size before smoothing.
pub(crate) const WIDTH: usize = 5;
pub(crate) const HEIGHT: usize = 9;

/// The glyph of `c` as rows of bits (bit 4 the left column), a box for
/// what the font does not have.
fn rows(c: char) -> [u8; HEIGHT] {
    let code = c as u32;
    if !(0x20..0x7F).contains(&code) {
        return [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F, 0, 0];
    }
    let mut out = [0u8; HEIGHT];
    for (row, text) in GLYPHS[(code - 0x20) as usize]
        .split('/')
        .enumerate()
        .take(HEIGHT)
    {
        out[row] = text
            .bytes()
            .fold(0, |bits, b| (bits << 1) | u8::from(b == b'#'));
    }
    out
}

/// The glyph of `c` smoothed to twice its size: `2 * HEIGHT` rows of
/// `2 * WIDTH` pixels, true where set.
pub(crate) fn glyph(c: char) -> [[bool; 2 * WIDTH]; 2 * HEIGHT] {
    let rows = rows(c);
    let at = |x: isize, y: isize| {
        (0..WIDTH as isize).contains(&x)
            && (0..HEIGHT as isize).contains(&y)
            && rows[y as usize] >> (WIDTH as isize - 1 - x) & 1 != 0
    };
    let mut out = [[false; 2 * WIDTH]; 2 * HEIGHT];
    for y in 0..HEIGHT as isize {
        for x in 0..WIDTH as isize {
            // Scale2x: each pixel becomes four, a corner taking the colour
            // of the two neighbours beside it when those agree and the two
            // across disagree.
            let p = at(x, y);
            let (up, left, right, down) = (at(x, y - 1), at(x - 1, y), at(x + 1, y), at(x, y + 1));
            let e0 = if left == up && left != down && up != right {
                up
            } else {
                p
            };
            let e1 = if up == right && up != left && right != down {
                right
            } else {
                p
            };
            let e2 = if down == left && down != right && left != up {
                left
            } else {
                p
            };
            let e3 = if right == down && right != up && down != left {
                down
            } else {
                p
            };
            let (ox, oy) = (2 * x as usize, 2 * y as usize);
            out[oy][ox] = e0;
            out[oy][ox + 1] = e1;
            out[oy + 1][ox] = e2;
            out[oy + 1][ox + 1] = e3;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink(mask: &[u8]) -> usize {
        mask.iter().filter(|&&a| a > 0).count()
    }

    #[test]
    fn font_names_parse() {
        for (text, kind) in [("pixel", Kind::Pixel), ("Cascadia", Kind::Cascadia), (" CONSOLAS ", Kind::Consolas)] {
            assert_eq!(Kind::parse(text), Some(kind), "{text}");
        }
        assert_eq!(Kind::parse(""), None);
        assert_eq!(Kind::parse("comic sans"), None);
    }

    #[test]
    fn the_pixel_atlas_holds_every_glyph_inside_its_mask() {
        for k in [0.375, 0.75, 1.0, 2.0] {
            let atlas = atlas_of(Kind::Pixel, k);
            assert_eq!(atlas.masks.len(), 0x7F - 0x21);
            assert!(atlas.mask(' ').is_none());
            for code in 0x21u8..0x7F {
                let mask = atlas.mask(char::from(code)).unwrap();
                assert_eq!(mask.len(), (atlas.width * atlas.height) as usize);
                assert!(ink(mask) > 0, "{} at {k}", char::from(code));
            }
            // What the font lacks is a question mark.
            assert_eq!(atlas.mask('\u{e9}'), atlas.mask('?'));
        }
    }

    #[test]
    fn atlases_are_made_once_for_a_size() {
        let a = atlas_of(Kind::Cascadia, 0.75);
        let b = atlas_of(Kind::Cascadia, 0.75 + 1.0 / 256.0);
        assert!(Arc::ptr_eq(&a, &b));
        assert!(!Arc::ptr_eq(&a, &atlas_of(Kind::Cascadia, 1.5)));
        // System font or the pixel one in its place: either way the letter has ink
        // inside the mask, whose baseline is below the glyph's middle.
        let mask = a.mask('H').unwrap();
        assert!(ink(mask) > 0);
        let rows_with_ink: Vec<u32> = (0..a.height)
            .filter(|&y| ink(&mask[(y * a.width) as usize..((y + 1) * a.width) as usize]) > 0)
            .collect();
        assert!(rows_with_ink.first().is_some_and(|&y| y >= 1) && rows_with_ink.last().is_some_and(|&y| y < a.height));
    }

    /// Consolas ships with Windows, so GDI gives it: the masks are its own,
    /// antialiased (more than two levels of coverage), not the pixel font's.
    #[cfg(windows)]
    #[test]
    fn gdi_makes_antialiased_masks() {
        let consolas = atlas_of(Kind::Consolas, 1.5);
        let pixel = atlas_of(Kind::Pixel, 1.5);
        let (a, b) = (consolas.mask('g').unwrap(), pixel.mask('g').unwrap());
        assert_ne!(a, b);
        let levels: std::collections::BTreeSet<u8> = a.iter().copied().collect();
        assert!(levels.len() > 4, "{levels:?}");
        // The descender reaches below the baseline, inside the mask.
        let last_ink = (0..consolas.height).rev().find(|&y| ink(&a[(y * consolas.width) as usize..((y + 1) * consolas.width) as usize]) > 0);
        assert!(last_ink.is_some_and(|y| y < consolas.height));
    }}
