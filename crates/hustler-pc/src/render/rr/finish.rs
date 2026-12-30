//! How wet and lacquered surfaces are finished, in a copy of ours.
//!
//! A wet road has the normals and roughness of its asphalt in the textures the surfaces were drawn into, and those of the water on it only in what a
//! program of the engine's makes of them for the reflections. It says for each point which of the two it chose. Both are something else's by the time the
//! upscaler is called.
//!
//! From Fidelity (`larp-gpu`'s `rr/hit/wet.rs`, GPL-3.0-or-later). There a pass of its own copies them, for want of a way to say what is in which layout.
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;

use super::copies::{self, Book, Copied, Ours, lock};
use super::gbuffer::Named;
use super::{Now, guides};
use crate::render::textures::Tex;

/// Of which surfaces it is: their normals, as they were drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Of {
    pub(crate) normals: Named,
    pub(crate) size: [u32; 2],
}

impl copies::Of for Of {
    fn is(&self, other: &Of) -> bool {
        self.size == other.size && self.normals.is(other.normals)
    }
    /// (The next frame's may be drawn into another texture.)
    fn leads(&self, next: &Of) -> bool {
        self.size == next.size
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Form {
    pub(crate) size: [u32; 2],
    /// Of the normals; which finish a point has is a plain byte.
    pub(crate) format: u32,
}

/// The normals with the roughness, and which finish.
pub(crate) type Copy = Copied<Form, [Ours; 2]>;

static BOOK: Mutex<Book<Of, Form, [Ours; 2]>> = Mutex::new(Book::new());

fn make(device: &ID3D12Device, form: &Form) -> Result<[Ours; 2], String> {
    let texture = |format| guides::texture(device, form.size, format, D3D12_RESOURCE_FLAG_NONE, "copy of the surfaces' finish").map(Ours);
    Ok([texture(form.format)?, texture(62)?])
}

/// The format the normals are read in, through a view in this one (0: as they are).
fn normals_format(of: u32, view: u32) -> Option<u32> {
    match (of, view) {
        (28, 0 | 28) | (27, 28) => Some(28),
        (87, 0 | 87) | (90, 87) => Some(87),
        _ => None,
    }
}

/// The plane of a texture that has which finish a point has: a texture of bytes, or the stencil beside depth. `view`: the format and plane of its view.
pub(crate) fn plane(tex: &Tex, [view, plane]: [u32; 2]) -> Option<u32> {
    match (tex.planes > 1, plane, view) {
        (true, 1, _) | (true, _, 22 | 47) => Some(1),
        (false, 0, 0 | 62) => matches!(tex.format, 60 | 62).then_some(0),
        _ => None,
    }
}

/// The size of a texture that has one level and one slice of one sample.
fn plain(tex: &Tex) -> Option<[u32; 2]> {
    let t = &tex.title;
    (t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && t.depth <= 1 && t.mips <= 1 && t.samples == 1).then_some([t.width as u32, t.height])
}

/// The program wrote `normals` (through a view in the format `view`) and `which` for the surfaces drawn into `surfaces`: where both are about to be copied to.
pub(crate) fn write(device: &ID3D12Device, now: Now, surfaces: (Named, &Tex), normals: &Tex, view: u32, which: &Tex) -> Result<Copy, String> {
    let size = plain(normals).ok_or("the finish of the surfaces is no plain picture")?;
    if plain(which) != Some(size) || plain(surfaces.1) != Some(size) {
        return Err(format!("the finish of the surfaces is {size:?}, and they are {:?}", plain(surfaces.1)));
    }
    let format = normals_format(normals.format, view).ok_or_else(|| format!("the finish of the surfaces is of format {} in {view}", normals.format))?;
    lock(&BOOK).write(now, Of { normals: surfaces.0, size }, Form { size, format }, |form| make(device, form))
}

/// The copy for a call whose surfaces have these normals.
pub(crate) fn read(device: &ID3D12Device, now: Now, normals: Named, render: [u32; 2]) -> Result<Copy, String> {
    lock(&BOOK).read(now, Of { normals, size: render }, |form| make(device, form), |_| Ok(()))
}

pub(super) fn forget() {
    lock(&BOOK).forget();
}

#[cfg(test)]
mod tests {
    use super::copies::Of as _;
    use super::*;

    #[test]
    fn a_finish_is_of_the_surfaces_it_was_made_of_and_waited_for_by_size() {
        let of = Of { normals: Named { id: 4, at: 0x40 }, size: [2656, 1104] };
        let turned = Of { normals: Named { id: 5, at: 0x50 }, ..of };
        assert!(of.is(&of) && !of.is(&turned));
        assert!(of.leads(&turned) && !of.leads(&Of { size: [2656, 1105], ..turned }));
    }

    #[test]
    fn normals_are_read_as_they_were_written() {
        assert_eq!([(28, 0), (28, 28), (27, 28), (87, 0), (90, 87)].map(|(f, v)| normals_format(f, v)), [28, 28, 28, 87, 87].map(Some));
        assert_eq!([(27, 0), (28, 29), (10, 0), (28, 87)].map(|(f, v)| normals_format(f, v)), [None; 4]);
    }
}
