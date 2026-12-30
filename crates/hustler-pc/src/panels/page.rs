// SPDX-License-Identifier: GPL-3.0-or-later
// Original work Copyright (C) Hustler / larp contributors (GNU GPL v3.0).
// Modifications Copyright (C) 2026 Moriz Brasco (AMER — https://github.com/MorizBrasco/amer).
//! What a panel says and where: words, boxes and columns, measured in the height of its text. Nothing of texels or of Windows.

/// Red, green, blue.
pub(super) type Colour = [u8; 3];

// AMER 7.0 Obsidian Carbon + Crimson Palette (exact match with AmerLauncher v7.0)
pub(super) const GROUND: Colour = [0x0B, 0x0C, 0x0F]; // #0B0C0F Obsidian
pub(super) const HEAD: Colour = [0x13, 0x15, 0x1A];   // #13151A Panel surface
pub(super) const CHOSEN: Colour = [0x1A, 0x1D, 0x24]; // #1A1D24 Selected / control
pub(super) const LINE: Colour = [0x23, 0x26, 0x2E];   // #23262E Hairline divider
pub(super) const EDGE: Colour = [0x38, 0x3C, 0x47];   // #383C47 Strong border
pub(super) const TEXT: Colour = [0xF5, 0xF6, 0xF8];   // #F5F6F8 Primary ink
pub(super) const QUIET: Colour = [0xA1, 0xA8, 0xB8];  // #A1A8B8 Secondary ink
pub(super) const MUTED: Colour = [0x6C, 0x73, 0x84];  // #6C7384 Muted label
pub(super) const ACCENT: Colour = [0xD9, 0x21, 0x36]; // #D92136 AMER Crimson
pub(super) const VALUE: Colour = [0xF5, 0xF6, 0xF8];  // #F5F6F8 Crisp active value
pub(super) const GOOD: Colour = [0x34, 0xD3, 0x99];   // #34D399 Emerald
pub(super) const WARN: Colour = [0xFB, 0xBF, 0x24];   // #FBBF24 Amber
pub(super) const BAD: Colour = [0xF4, 0x3F, 0x5E];    // #F43F5E Rose

// AMER S6 Edge-Fade Vignette palette (F9 Small, matched 1:1 with Classic & Legacy)
pub(super) const S6_WHITE: Colour = [244, 240, 242];
pub(super) const S6_LABEL: Colour = [180, 164, 170];
pub(super) const S6_FG: Colour = [140, 224, 168];
pub(super) const S6_NATIVE: Colour = [242, 201, 76];
pub(super) const S6_WINE: Colour = [218, 96, 132];

/// Where words stand in the room they have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Side {
    Left,
    Middle,
    Right,
}

/// How words look.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct How {
    pub(super) colour: Colour,
    /// How much larger than the panel's text.
    pub(super) em: f32,
    pub(super) bold: bool,
    /// Condensed AAA heading face (`Bahnschrift SemiBold Condensed`), matching Classic F10 & F9.
    pub(super) heading: bool,
    pub(super) side: Side,
    /// They go on in the next line. (Otherwise they are one line in the middle of their room, cut off where it ends.)
    pub(super) wrap: bool,
}

impl How {
    pub(super) const fn of(colour: Colour) -> How {
        How { colour, em: 1.0, bold: false, heading: false, side: Side::Left, wrap: false }
    }

    pub(super) const fn em(self, em: f32) -> How {
        How { em, ..self }
    }

    pub(super) const fn bold(self) -> How {
        How { bold: true, ..self }
    }

    pub(super) const fn heading(self) -> How {
        How { heading: true, bold: true, ..self }
    }

    pub(super) const fn at(self, side: Side) -> How {
        How { side, ..self }
    }

    pub(super) const fn wrap(self) -> How {
        How { wrap: true, ..self }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Mark {
    Box { at: [f32; 2], size: [f32; 2], colour: Colour },
    Words { at: [f32; 2], size: [f32; 2], text: String, how: How },
    /// Numbers side by side, the last at the right, each as a column as high as it is large: one of `top` fills the room. Each of `lines` is a
    /// line across.
    Columns { at: [f32; 2], size: [f32; 2], numbers: Vec<f32>, top: f32, lines: Vec<f32>, colour: fn(f32) -> Colour },
}

/// How much a panel covers of the picture under it.
const COVERS: f32 = 0.94;

/// A panel. (Boxes and columns lie in the order they were put there; words lie over all of them.)
#[derive(Clone, Debug, Default)]
pub(super) struct Page {
    pub(super) size: [f32; 2],
    pub(super) covers: f32,
    /// Soft elliptical S6 Edge-Fade Vignette with zero hard border (F9 Small).
    pub(super) vignette: bool,
    pub(super) marks: Vec<Mark>,
}

impl Page {
    pub(super) fn wide(width: f32) -> Page {
        Page { size: [width, 0.0], covers: COVERS, vignette: false, marks: Vec::new() }
    }

    /// Room as high as this below what there is: where it begins.
    pub(super) fn more(&mut self, height: f32) -> f32 {
        let y = self.size[1];
        self.size[1] += height;
        y
    }

    pub(super) fn fill(&mut self, at: [f32; 2], size: [f32; 2], colour: Colour) {
        self.marks.push(Mark::Box { at, size, colour });
    }

    pub(super) fn words(&mut self, at: [f32; 2], size: [f32; 2], text: impl Into<String>, how: How) {
        self.marks.push(Mark::Words { at, size, text: text.into(), how });
    }

    /// A thin line across, `margin` from both sides.
    pub(super) fn rule(&mut self, margin: f32) {
        let y = self.more(0.06);
        self.fill([margin, y], [self.size[0] - 2.0 * margin, 0.06], LINE);
    }

    /// All words on it, for tests.
    #[cfg(test)]
    pub(super) fn text(&self) -> Vec<&str> {
        let words = |m| if let &Mark::Words { ref text, .. } = m { Some(text.as_str()) } else { None };
        self.marks.iter().filter_map(words).collect()
    }
}
