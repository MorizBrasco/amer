//! How far the rays of reflections went, in a copy of ours.
//!
//! The program that puts a frame's reflections together with those of the frames before writes it, and something else is in that texture by the time the
//! upscaler is called. There are two such programs. Where one ray stands for four points of the picture it is the distance itself. Where every point has
//! a ray of its own (the engine's finest quality) it is the depth of what the mirror shows: the surface's and the ray's length together.
//!
//! A copy belongs to the picture whose depth and motion the program read with it: mirrors and probes have reflections of their own.
//!
//! From Fidelity (`larp-gpu`'s `rr/hit.rs`, GPL-3.0-or-later).
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

use super::copies::{self, Book, Copied, Ours, lock};
use super::gbuffer::Named;
use super::{Now, guides};
use crate::render::textures::Tex;

/// Whose reflections they are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Of {
    pub(crate) depth: Named,
    pub(crate) motion: Named,
    /// A point of the picture has the texel at its place shifted right by so much.
    pub(crate) shift: u32,
    /// It is the depth of what the mirror shows.
    pub(crate) mirror: bool,
}

impl copies::Of for Of {
    fn is(&self, other: &Of) -> bool {
        (self.shift, self.mirror) == (other.shift, other.mirror) && self.depth.is(other.depth) && self.motion.is(other.motion)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Form {
    pub(crate) size: [u32; 2],
    pub(crate) format: u32,
}

pub(crate) type Copy = Copied<Form, Ours>;

static BOOK: Mutex<Book<Of, Form, Ours>> = Mutex::new(Book::new());

/// The numbers a texture of this format has are read as these. (The distance itself is known in one format only.)
fn format(of: u32, mirror: bool) -> Option<u32> {
    let decimals = match of {
        1 | 2 => 2,
        9 | 10 => 10,
        15 | 16 => 16,
        33 | 34 => 34,
        39 | 41 => 41,
        53 | 54 => 54,
        _ => return None,
    };
    (mirror || decimals == 10).then_some(decimals)
}

fn make(device: &ID3D12Device, form: &Form) -> Result<Ours, String> {
    guides::texture(device, form.size, form.format, D3D12_RESOURCE_FLAG_NONE, "copy of the reflections' distances").map(Ours)
}

/// The program wrote `from`: where it is about to be copied to.
pub(crate) fn write(device: &ID3D12Device, now: Now, of: Of, from: &Tex) -> Result<Copy, String> {
    if of.mirror && of.shift != 0 {
        return Err("the program for a ray at every point ran where there is one for four".into());
    }
    let t = &from.title;
    let flat = t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && t.depth <= 1 && t.samples == 1;
    let format = format(from.format, of.mirror).filter(|_| flat).ok_or_else(|| format!("the reflections' distances are in a texture we do not know ({t:?})"))?;
    lock(&BOOK).write(now, of, Form { size: [t.width as u32, t.height], format }, |form| make(device, form))
}

/// So many texels the reflections of a picture take.
fn extent(render: [u32; 2], shift: u32) -> [u32; 2] {
    render.map(|n| n.div_ceil(1 << shift))
}

/// The copy for a call for a picture of `render`, and whether it is the depth of what the mirror shows. An error says why there is none.
pub(crate) fn read(device: &ID3D12Device, now: Now, [depth, motion]: [Named; 2], render: [u32; 2], shift: u32) -> Result<(Copy, bool), String> {
    let mut book = lock(&BOOK);
    // (Of the two programs the one that ran last runs on.)
    let mirror = book.last().is_some_and(|l| l.mirror);
    let wants = extent(render, shift);
    let fits = |f: &Form| if f.size[0] >= wants[0] && f.size[1] >= wants[1] { Ok(()) } else { Err(format!("the reflections' distances are {:?}, not {wants:?}", f.size)) };
    let copy = book.read(now, Of { depth, motion, shift, mirror }, |form| make(device, form), fits)?;
    Ok((copy, mirror))
}

pub(super) fn forget() {
    lock(&BOOK).forget();
}

#[cfg(test)]
mod tests {
    use super::copies::Of as _;
    use super::*;

    #[test]
    fn a_copy_is_the_calls_only_with_its_own_depth_and_motion() {
        let name = |id: u32, at: u64| Named { id, at };
        let of = Of { depth: name(1, 0x10), motion: name(2, 0x20), shift: 1, mirror: false };
        assert!(of.is(&of));
        assert!(of.is(&Of { depth: name(7, 0x10), motion: name(8, 0x20), ..of }), "the same memory by other names");
        for other in [
            Of { depth: name(7, 0x70), ..of },
            Of { motion: name(8, 0x80), ..of },
            Of { shift: 0, ..of },
            Of { mirror: true, ..of },
            Of { depth: name(7, 0), motion: name(8, 0), ..of },
        ] {
            assert!(!of.is(&other), "{other:?}");
        }
    }

    #[test]
    fn a_copy_has_decimals_of_a_size_we_know() {
        assert_eq!([9, 10, 41, 34, 28].map(|f| format(f, false)), [Some(10), Some(10), None, None, None]);
        assert_eq!([1, 9, 15, 33, 39, 53].map(|f| format(f, true)), [2, 10, 16, 34, 41, 54].map(Some));
        // No sign, or no decimals: not the depth of a mirror's picture, which is below nought where the point has a ray of its own.
        assert_eq!([56, 26, 42, 45].map(|f| format(f, true)), [None; 4]);
    }

    #[test]
    fn half_a_picture_is_rounded_up() {
        assert_eq!([extent([3441, 1441], 0), extent([3441, 1441], 1), extent([1, 1], 1)], [[3441, 1441], [1721, 721], [1, 1]]);
    }
}
